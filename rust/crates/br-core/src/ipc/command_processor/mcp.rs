// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! MCP pipe verbs of plan 0.4.2 item 7.3: `tools`, `client {json}` and `tool <name> {json}`.

use std::collections::HashMap;
use std::time::Duration;
use std::sync::atomic::Ordering;

use br_contracts::gate_names::gate_rule_name_ok;
use br_contracts::mcp_prompt;
use br_contracts::mcp_tools::{
    AppSpan, AppUse, MCP_TOOLS, McpApproval, McpReplay, McpToolDef, McpToolsState, mcp_tool,
};
use br_contracts::{CaptureDetail, CaptureKind, CaptureMeta, SearchResponse, ThumbData};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Map, Value, json};

use super::{ClientSession, CommandProcessor, PipeKind, Reply};
use crate::ai::{BasicTextRedactor, rule_assist};
use crate::ai::cloud_describer::OutgoingImage;
use crate::cancel::CancelToken;
use crate::core_json::CoreJson;
use crate::program_bypass::{AskKind, ProgramId};
use crate::ipc::mcp_gate::{McpApprovalAnswer, McpApprovalRequest, McpClientInfo};
use crate::ipc::pipe_stream::PipeStream;
use crate::log::Log;
use crate::store::EncryptedStore;
use crate::text_redaction::RedactionOptions;
use crate::{AgentError, GateCall, GateSource};

const MAX_PERIOD: ChronoDuration = ChronoDuration::hours(24);
const SPAN_GAP_MS: i64 = 5 * 60 * 1000;
const PERIOD_ROWS: i32 = 50_000;
const MAX_PAUSE_MINUTES: i64 = 60;
const MAX_RULES_READ: usize = 256;
const MASKED_SNIPPET_CHARS: usize = 300;
const SNIPPET_CONTEXT_BYTES: usize = 2048;

impl CommandProcessor {
    pub const ERR_TOOL_OFF: &'static str = "This tool is turned off in BetterRecall.";
    pub const ERR_CLIENT_BLOCKED: &'static str = "This program is not allowed to use BetterRecall.";
    pub const ERR_TOOL_DENIED: &'static str = "The user did not allow this request.";
    pub const ERR_TOOL_LOCKED: &'static str =
        "BetterRecall was locked before this request could run. Try again after unlocking.";
    pub const ERR_TOOL_TURNED_OFF: &'static str =
        "This tool was turned off before the request could run.";
    pub const ERR_TOOL_UNKNOWN: &'static str = "Unknown tool.";
    pub const ERR_PERIOD: &'static str =
        "Give from (and optionally to) as ISO 8601 times; a period may be at most 24 hours.";
    pub const USAGE_TOOL: &'static str = "Usage: tool <name> {json arguments}";
    pub const USAGE_CLIENT: &'static str = "Usage: client {\"name\":\"...\"}";

    pub(super) fn mcp_tools_state(&self) -> McpToolsState {
        let m = self.live().mcp;
        McpToolsState {
            enabled: MCP_TOOLS
                .iter()
                .filter(|d| m.tool_on(d.name))
                .map(|d| d.name.to_string())
                .collect(),
            full_images: m.full_images,
        }
    }

    pub(super) fn mcp_tools_verb(&self, rest: &str) -> Reply {
        if !rest.trim().is_empty() {
            return Reply::err("Usage: tools");
        }
        Reply::ok(CoreJson::to_string(&self.mcp_tools_state()).unwrap())
    }

    pub(super) fn mcp_client_verb(&self, s: &mut ClientSession, rest: &str) -> Reply {
        let Ok(Value::Object(o)) = serde_json::from_str::<Value>(rest.trim()) else {
            return Reply::err(Self::USAGE_CLIENT);
        };
        let Some(name) = o.get("name").and_then(Value::as_str) else {
            return Reply::err(Self::USAGE_CLIENT);
        };
        set_claim(s, name);
        Reply::ok("null".to_string())
    }

    pub const USAGE_MCP_APPROVALS: &'static str =
        "Usage: mcp-approvals | mcp-approvals remove <client> | mcp-approvals end <id>";

    pub(super) fn mcp_approvals_verb(&self, s: &ClientSession, rest: &str) -> Reply {
        let rest = rest.trim();
        if let Some(locked) = self.lock_error(PipeKind::Ui) {
            return Reply::err(locked);
        }
        if rest.is_empty() {
            return self.mcp_approvals_reply();
        }
        let (sub, client) = super::split_verb(rest);
        if sub.eq_ignore_ascii_case("end") && !client.trim().is_empty() {
            if !self.mcp_gate.end_temporary(client.trim()) {
                return Reply::err("That approval has ended already.");
            }
            self.audit(s, "mcp-approvals end", 1, "");
            return self.mcp_approvals_reply();
        }
        if !sub.eq_ignore_ascii_case("remove") || client.trim().is_empty() {
            return Reply::err(Self::USAGE_MCP_APPROVALS);
        }
        if let Some(locked) = self.lock_error(PipeKind::Ui) {
            return Reply::err(locked);
        }
        if !self.mcp_gate.remove(client.trim()) {
            return Reply::err("No stored approvals for that program.");
        }
        self.audit(s, "mcp-approvals remove", 1, "");
        self.mcp_approvals_reply()
    }

    fn mcp_approvals_reply(&self) -> Reply {
        self.mcp_note_redaction();
        let list = json!({ "items": self.mcp_gate.standing(), "temporary": self.mcp_gate.temporary() });
        Reply::ok(CoreJson::to_string(&list).unwrap())
    }

    pub(super) fn mcp_switch_error(&self, s: &ClientSession, tool: &str) -> Option<Reply> {
        (s.kind == PipeKind::Mcp && !self.live().mcp.tool_on(tool))
            .then(|| Reply::err(Self::ERR_TOOL_OFF))
    }

    fn mcp_client_of(&self, s: &mut ClientSession) -> McpClientInfo {
        if s.mcp_client.is_none() {
            let mut c = self.d.agent.mcp_client(s.pid);
            c.claim = s.mcp_claim.clone();
            s.mcp_client = Some(c);
        }
        s.mcp_client.clone().unwrap_or_else(McpClientInfo::unknown)
    }

    fn mcp_program(&self, s: &mut ClientSession) -> Option<ProgramId> {
        ProgramId::of(&self.mcp_client_of(s), s.created.map(|c| format!("process:{}:{c}", s.pid)))
    }

    fn mcp_authorize(
        &self,
        s: &mut ClientSession,
        def: &'static McpToolDef,
        detail: Option<String>,
        ct: &CancelToken,
    ) -> Result<(), Reply> {
        if def.approval == McpApproval::None {
            return Ok(());
        }
        let client = self.mcp_client_of(s);
        if def.approval == McpApproval::AskRead {
            return self.read_refused(s, &format!("mcp {}", def.name), ct).map_or(Ok(()), Err);
        }
        let who = self.mcp_program(s);
        let kind = match def.approval {
            McpApproval::AskImages => AskKind::McpImages,
            _ => AskKind::McpTool(def.name.to_string()),
        };
        if let Some(by) = self.d.settings.bypass().covers(who.as_ref(), &kind) {
            self.audit(
                s,
                &format!("mcp {} bypass {by} ({})", def.name, client.label()),
                1,
                "",
            );
            return Ok(());
        }
        if self.mcp_gate.granted(&client, def) {
            return Ok(());
        }
        let req = McpApprovalRequest {
            tool: def.name,
            action: def.action,
            approval: def.approval,
            client: client.clone(),
            detail,
            via_cli: false,
            keep: self.keep_check(),
            pass_wait: None,
        };
        // LOCK: capture pipe_lock_epoch before blocking on user approval; re-check after so a lock during the prompt cancels the grant.
        let epoch = self.pipe_lock_epoch.load(Ordering::SeqCst);
        let locked_since = || {
            self.pipe_lock_epoch.load(Ordering::SeqCst) != epoch
                || self.lock_error(PipeKind::Mcp).is_some()
        };
        let turned_off = || !self.live().mcp.tool_on(def.name);
        let peer = s.peer.clone();
        let hung_up = || ct.is_cancelled() || peer.as_ref().is_some_and(PipeStream::peer_gone);
        let abandoned = || hung_up() || locked_since() || turned_off();
        let (mut answer, sure) = self.ask_user(s, &req, &abandoned, ct);
        // PRIVACY: "Always allow" is saved only after Windows Hello or the password.
        if answer == McpApprovalAnswer::Always && !sure {
            answer = McpApprovalAnswer::Deny;
        }
        let (locked, off) = (locked_since(), turned_off());
        let still_valid = !locked && !off && !hung_up() && !self.is_blocked(who.as_ref());
        let allowed = still_valid
            && req.answers().contains(&answer)
            && self.mcp_gate.record(&client, def, answer);
        if allowed {
            self.d.settings.bypass().note_approved(who.as_ref(), &client.display, kind);
            Ok(())
        } else {
            self.audit(
                s,
                &format!("mcp {} denied ({})", def.name, client.label()),
                0,
                "",
            );
            Err(Reply::err(if locked {
                Self::ERR_TOOL_LOCKED
            } else if off {
                Self::ERR_TOOL_TURNED_OFF
            } else {
                Self::ERR_TOOL_DENIED
            }))
        }
    }

    pub(super) fn mcp_tool_verb(
        &self,
        s: &mut ClientSession,
        rest: &str,
        ct: &CancelToken,
    ) -> Reply {
        let (name, args) = if rest.trim_start().starts_with('{') {
            let Ok(Value::Object(mut env)) = serde_json::from_str::<Value>(rest.trim()) else {
                return Reply::err(Self::USAGE_TOOL);
            };
            let Some(Value::String(name)) = env.remove("name") else {
                return Reply::err(Self::USAGE_TOOL);
            };
            let args = match env.remove("args") {
                None | Some(Value::Null) => Map::new(),
                Some(Value::Object(o)) => o,
                Some(_) => return Reply::err(Self::USAGE_TOOL),
            };
            if let Some(Value::String(claim)) = env.remove("client") {
                set_claim(s, &claim);
            }
            (name, args)
        } else {
            let (name, json_text) = super::split_verb(rest);
            let args = if json_text.trim().is_empty() {
                Map::new()
            } else {
                match serde_json::from_str::<Value>(json_text) {
                    Ok(Value::Object(o)) => o,
                    _ => return Reply::err(Self::USAGE_TOOL),
                }
            };
            (name.to_string(), args)
        };
        let Some(def) = mcp_tool(&name) else {
            return Reply::err(Self::ERR_TOOL_UNKNOWN);
        };
        if !self.live().mcp.tool_on(def.name) {
            return Reply::err(Self::ERR_TOOL_OFF);
        }
        // PRIVACY: a blocked AI client can only lock BetterRecall.
        let who = self.mcp_program(s);
        if def.name != "lock" && self.is_blocked(who.as_ref()) {
            self.audit_http_throttled(s, &format!("mcp {} refused blocked", def.name));
            return Reply::err(Self::ERR_CLIENT_BLOCKED);
        }
        if !matches!(def.name, "lock" | "resume_capture" | "wiki")
            && let Some(locked) = self.lock_error(PipeKind::Mcp)
        {
            return Reply::err(locked);
        }
        if def.group == "images" && !self.d.redactor.as_ref().is_some_and(|r| r.redacts_images()) {
            return Reply::err(Self::ERR_IMAGES_UNCHECKED);
        }
        let period = match def.name {
            "app_timeline" | "list_apps" | "get_transcript" | "get_images" => {
                match self.mcp_period(&args) {
                    Some(p) => Some(p),
                    None => return Reply::err(Self::ERR_PERIOD),
                }
            }
            _ => None,
        };
        if def.name == "get_images" && period.is_none() {
            return Reply::err(Self::ERR_PERIOD);
        }
        let settings_patch = if def.name == "change_settings" {
            match self.mcp_settings_patch(&args) {
                Ok(p) => Some(p),
                Err(msg) => return Reply::err(&msg),
            }
        } else {
            None
        };
        let pause_minutes = if def.name == "pause_capture" {
            match args.get("minutes").and_then(Value::as_i64) {
                Some(m) if (1..=MAX_PAUSE_MINUTES).contains(&m) => m,
                _ => return Reply::err("Give minutes from 1 to 60."),
            }
        } else {
            0
        };
        if def.name.starts_with("gate_") && def.name != "gate_docs" && !self.settings().gate.enabled {
            return Reply::err("Recall Gate is off. Turn it on in Settings > Recall Gate first.");
        }
        let gate_prep = match def.name {
            "gate_set" | "gate_delete" => match self.mcp_gate_prepare(def.name, &args, &self.mcp_client_of(s).label()) {
                Ok(p) => Some(p),
                Err(msg) => return Reply::err(&msg),
            },
            _ => None,
        };
        let gate_out = match def.name {
            "gate_run" | "gate_emit" => match self.mcp_gate_outside_prepare(def.name, &args) {
                Ok(p) => Some(p),
                Err(msg) => return Reply::err(&msg),
            },
            _ => None,
        };
        let detail = settings_patch
            .as_ref()
            .map(|p| self.mcp_settings_detail(p))
            .or_else(|| gate_prep.as_ref().map(|p| p.detail.clone()))
            .or_else(|| gate_out.as_ref().map(|p| p.detail.clone()))
            .or_else(|| (def.group == "images").then(|| mcp_prompt::RedactionLevel::of(&self.live().privacy).note().to_string()));
        // PRIVACY: gate_run asks every call unless the rule opted in with mcp = true (which needed presence to save).
        let redaction = (def.group == "images").then(|| self.mcp_note_redaction());
        let skip_ask = gate_out.as_ref().is_some_and(|p| p.no_ask);
        if !skip_ask
            && let Err(r) = self.mcp_authorize(s, def, detail.clone(), ct)
        {
            return r;
        }
        if redaction.is_some_and(|r| r != self.mcp_note_redaction()) {
            return Reply::err("Settings changed while waiting for approval. Try again.");
        }
        if let Some(ref prep) = gate_prep {
            match self.mcp_gate_prepare(def.name, &args, &self.mcp_client_of(s).label()) {
                Ok(again) if again.detail == prep.detail => {}
                Ok(_) => return Reply::err("The rules changed while waiting for approval. Try again."),
                Err(msg) => return Reply::err(&msg),
            }
        }
        if let Some(ref patch) = settings_patch {
            let Value::Object(map) = patch else {
                return Reply::err(Self::ERR_INTERNAL);
            };
            let mut again = Map::new();
            again.insert("settings".to_string(), Value::Object(map.clone()));
            if let Err(msg) = self.mcp_settings_patch(&again) {
                return Reply::err(&msg);
            }
            if detail.as_deref() != Some(self.mcp_settings_detail(patch).as_str()) {
                return Reply::err("Settings changed while waiting for approval. Try again.");
            }
        }
        let label = self.mcp_client_of(s).label();
        let res = match def.name {
            "app_timeline" | "list_apps" => {
                let (from, to) = period.unwrap_or_default();
                self.mcp_app_tools(s, def.name, from, to, &args)
            }
            "get_transcript" => {
                let (from, to) = period.unwrap_or_default();
                self.mcp_transcript(s, from, to, &args)
            }
            "list_replays" => self.mcp_list_replays(s),
            "capture_neighbors" => self.mcp_neighbors(s, &args),
            "lock" => {
                self.lock_now();
                self.mcp_gate.clear_temporary();
                self.audit(s, &format!("mcp lock ({label})"), 1, "");
                Ok(json!({ "locked": true }))
            }
            "resume_capture" => {
                self.d.agent.resume("mcp");
                let refused = self.d.agent.is_panic_paused();
                let what = if refused { "resume_capture refused" } else { "resume_capture" };
                self.audit(s, &format!("mcp {what} ({label})"), i32::from(!refused), "");
                if refused {
                    return Reply::err(Self::ERR_RESUME_LOCKED);
                }
                let st = self.d.agent.get_status();
                let mut reply = json!({ "paused": st.paused });
                if st.user_paused {
                    reply["note"] = Value::from(Self::NOTE_PAUSE_STAYS);
                }
                Ok(reply)
            }
            "pause_capture" => {
                self.d.agent.pause(
                    Some(Duration::from_secs(pause_minutes as u64 * 60)),
                    &format!("mcp:{label}"),
                );
                self.audit(
                    s,
                    &format!("mcp pause_capture {pause_minutes} min ({label})"),
                    1,
                    "",
                );
                Ok(json!({ "paused": true, "minutes": pause_minutes, "by": label }))
            }
            "get_images" => {
                let (from, to) = period.unwrap_or_default();
                self.mcp_get_images(s, from, to, &args, ct)
            }
            "get_app_screenshot" => self.mcp_app_screenshot(s, &args, ct),
            "capture_app_now" => self.mcp_capture_now(s, &args, ct),
            "get_replay_frames" => self.mcp_replay_frames(s, &args, ct),
            "change_settings" => {
                let patch = settings_patch.unwrap_or(Value::Null);
                match self.d.settings.try_update(&patch) {
                    Some(err) => Err(err),
                    None => {
                        self.audit(
                            s,
                            &format!("mcp change_settings {} ({label})", patch_keys(&patch)),
                            1,
                            "",
                        );
                        Ok(json!({ "changed": patch }))
                    }
                }
            }
            "wiki" => {
                let word = |key: &str| match args.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(Value::String(s)) => Ok(Some(s.as_str())),
                    Some(_) => Err(format!("{key} must be text.")),
                };
                let res = word("page")
                    .and_then(|page| Ok((page, word("section")?, word("query")?)))
                    .and_then(|(page, section, query)| br_wiki::ai::answer(page, section, query));
                // PRIVACY: the guide holds nothing of the user, so its calls are merged into one row a minute and don't push real reads out of the list.
                let merged = self.connect_audit.admit(&format!("{}|mcp wiki|{}", s.pipe_label(), s.image), self.monotonic_now());
                if merged > 0 {
                    self.audit(s, &format!("mcp wiki ({label})"), merged, "");
                }
                res.map(|text| json!({ "text": text }))
            }
            "gate_docs" => Ok(json!({ "docs": GATE_DOCS })),
            "gate_list" => self.mcp_gate_call(GateCall::List).map(|mut v| {
                // PRIVACY: the last result can quote a value of a rule and the trigger a folder or a pattern, so only their kind goes to the client.
                for r in v.get_mut("rules").and_then(Value::as_array_mut).into_iter().flatten() {
                    r["lastResult"] = super::public_result_class(r.get("lastResult"));
                    if let Some(Value::String(t)) = r.get_mut("trigger") {
                        *t = t.split_whitespace().next().unwrap_or_default().to_string();
                    }
                }
                json!({ "rules": v.get("rules").cloned().unwrap_or(Value::Null), "powerful": v.get("powerful").cloned().unwrap_or(Value::Null) })
            }),
            "gate_get" => match args.get("rule").and_then(Value::as_str) {
                Some(rule) if gate_rule_name_ok(rule) => {
                    let res = self.mcp_gate_get(&label, rule);
                    self.audit(s, &format!("mcp gate_get ({label})"), i32::from(res.is_ok()), "");
                    res
                }
                _ => Err(Self::ERR_GATE_RULE_NAME.to_string()),
            },
            "gate_run" | "gate_emit" => {
                let prep = gate_out.unwrap_or_default();
                let call = if def.name == "gate_run" {
                    GateCall::Run { rule: prep.name, dry: false, source: GateSource::Mcp, payload: prep.payload, caller: None }
                } else {
                    GateCall::Emit { message: prep.name, source: GateSource::Mcp, payload: prep.payload }
                };
                let res = self.mcp_gate_call(call);
                self.audit(s, &format!("mcp {} ({label})", def.name), i32::from(res.is_ok()), "");
                res
            }
            "gate_status" => self
                .mcp_gate_call(GateCall::OutsideList)
                .and_then(|v| serde_json::from_str(&super::public_rule_list(&v.to_string(), true)).map_err(|_| Self::ERR_INTERNAL.to_string())),
            "gate_history" => match args.get("rule").and_then(Value::as_str) {
                Some(rule) if gate_rule_name_ok(rule) => self
                    .mcp_gate_call(GateCall::OutsideHistory { rule: rule.to_string() })
                    .and_then(|v| serde_json::from_str(&super::public_history(&v.to_string())).map_err(|_| Self::ERR_INTERNAL.to_string())),
                _ => Err(Self::ERR_GATE_RULE_NAME.to_string()),
            },
            "gate_set" | "gate_delete" => {
                let prep = gate_prep.unwrap_or_default();
                let res = match def.name {
                    "gate_set" => self.mcp_set_rule(&prep.toml, prep.without_secrets.as_deref(), false),
                    _ => self.mcp_gate_call(GateCall::DeleteRule { rule: prep.rule, presence_ok: false, dry: false }),
                };
                if res.is_ok() {
                    self.audit(s, &format!("mcp {} ({label})", def.name), 1, "");
                }
                res
            }
            "save_replay" => match self.d.agent.save_replay(ct) {
                Ok(clip) => {
                    self.audit(s, &format!("mcp save_replay ({label})"), 1, "");
                    Ok(json!(McpReplay {
                        app: String::new(),
                        id: clip.id,
                        ts: clip.ts,
                        duration_ms: clip.duration_ms,
                    }))
                }
                Err(e) => Err(e.to_string()),
            },
            _ => Err(Self::ERR_TOOL_UNKNOWN.to_string()),
        };
        // PRIVACY: a lock that came during the read holds the result back, as search and get do.
        if matches!(
            def.name,
            "app_timeline" | "list_apps" | "get_transcript" | "list_replays" | "capture_neighbors"
        ) && let Some(locked) = self.lock_error(PipeKind::Mcp)
        {
            return Reply::err(locked);
        }
        match res {
            Ok(v) => Reply::ok(CoreJson::to_string(&v).unwrap()),
            Err(msg) => Reply::err(&msg),
        }
    }

    pub const NOTE_PAUSE_STAYS: &'static str = "This ended only the pause that an AI app set. The user or another program also paused capture, and that pause stays on.";
    pub const ERR_GATE_RULE_NAME: &'static str = "Give the rule name: text without line breaks, up to 128 bytes.";
    pub const ERR_GATE_PRESENCE: &'static str = "This change adds or changes powerful steps (PowerShell, program, write file, HTTP, pipe, webhook, Home Assistant), pause, resume, replay save, gpu or a public emit, a call or emit that starts a rule with such steps, running while locked, outside = true, or mcp = true. Only the user can save it, in the Recall Gate Editor on this PC.";

    fn mcp_gate_call(&self, call: GateCall) -> Result<Value, String> {
        match self.d.agent.gate(call) {
            Ok(text) => serde_json::from_str(&text).map_err(|_| Self::ERR_INTERNAL.to_string()),
            Err(AgentError::InvalidOperation(msg)) if msg.starts_with("Confirm presence first.") => {
                Err(Self::ERR_GATE_PRESENCE.to_string())
            }
            Err(AgentError::InvalidOperation(msg)) => Err(msg),
            Err(AgentError::NotSupported) => Err("Recall Gate is not available.".to_string()),
            Err(e) => {
                Log::error_err("mcp gate failed", &e.to_string());
                Err(Self::ERR_INTERNAL.to_string())
            }
        }
    }

    pub const ERR_GATE_SECRET_UNKNOWN: &'static str = "This rule has a placeholder such as <secret-1> that does not belong to the saved rule with this name. Read the rule with gate_get, keep its placeholders exactly as they are, and never make up new ones.";
    pub const ERR_GATE_SECRET_STALE: &'static str = "The placeholders in this rule are out of date. Read the rule again with gate_get, then send the change.";
    pub const ERR_GATE_SECRET_MOVED: &'static str = "A placeholder was moved, or its step or trigger was changed. Leave every step and trigger with a placeholder exactly as gate_get showed it.";
    pub const ERR_GATE_SECRET_READ: &'static str = "This change could make a hidden value readable: a step uses a variable or result that can hold it, a step sets a variable or payload that a step with a hidden value uses, or a step was removed or moved that such a value depends on. Only the user can make this change, in the Recall Gate Editor on this PC.";
    pub const ERR_GATE_SECRET_INVALID: &'static str = "The rule is not valid with its hidden values put back. Leave the parts with placeholders as gate_get showed them.";

    fn mcp_rules_read(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), String>> {
        self.mcp_rules_read.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn mcp_gate_get(&self, client: &str, rule: &str) -> Result<Value, String> {
        let v = self.mcp_gate_call(GateCall::GetRule { rule: rule.to_string() })?;
        let toml = v.get("toml").and_then(Value::as_str).ok_or(Self::ERR_INTERNAL)?;
        let red = rule_assist::redact_for_mcp(toml);
        let mut read = self.mcp_rules_read();
        if read.len() >= MAX_RULES_READ {
            read.clear();
        }
        read.insert((client.to_string(), rule.to_string()), crate::rules_hash(toml));
        Ok(json!({ "rule": rule, "toml": red.text, "hidden": red.count }))
    }

    // PRIVACY: placeholders are filled only from the exact rule text this client read, so a number never stands for another secret, and only where the value stays hidden from the client.
    fn mcp_fill_secrets(&self, client: &str, toml: &str) -> Result<(String, String, String), String> {
        if rule_assist::has_broken_placeholder(toml) {
            return Err(Self::ERR_GATE_SECRET_UNKNOWN.to_string());
        }
        let hidden = rule_assist::has_placeholder(toml);
        let name = rule_name_of(toml).ok_or(Self::ERR_GATE_SECRET_UNKNOWN)?;
        let read = self.mcp_rules_read().get(&(client.to_string(), name.clone())).cloned();
        let saved = self
            .mcp_gate_call(GateCall::GetRule { rule: name.clone() })
            .map_err(|_| Self::ERR_GATE_SECRET_UNKNOWN)?;
        let saved = saved.get("toml").and_then(Value::as_str).ok_or(Self::ERR_INTERNAL)?;
        if hidden && read.as_deref() != Some(crate::rules_hash(saved).as_str()) {
            return Err(Self::ERR_GATE_SECRET_STALE.to_string());
        }
        let red = rule_assist::redact_for_mcp(saved);
        let back = red.restore(toml);
        if !back.invented.is_empty() {
            return Err(Self::ERR_GATE_SECRET_UNKNOWN.to_string());
        }
        if !rule_assist::stays_hidden(&back) {
            return Err(Self::ERR_GATE_SECRET_MOVED.to_string());
        }
        let numbers = red.secrets.keys().map(|n| (*n, n.to_string())).collect();
        Ok((name, back.text, rule_assist::restore(toml, &numbers).text))
    }

    fn mcp_folder_hidden(&self, toml: &str) -> bool {
        toml.contains(rule_assist::USER_FOLDER)
            && rule_name_of(toml)
                .and_then(|rule| self.mcp_gate_call(GateCall::GetRule { rule }).ok())
                .and_then(|v| v.get("toml").and_then(Value::as_str).map(rule_assist::redact_for_mcp))
                .is_some_and(|red| red.hides_user_folder())
    }

    // PRIVACY: the agent compares whole steps, so a hidden value stays in the step it was in and no other step can read it.
    fn mcp_change(&self, rule: String, toml: Option<String>, marked: Option<String>) -> Result<bool, String> {
        let v = self.mcp_gate_call(GateCall::McpChange { rule, toml, marked })?;
        Ok(v.get("needsPresence").and_then(Value::as_bool).unwrap_or(true))
    }

    // PRIVACY: an error can quote the rule, so with secrets in it only the lines that the same rule gives without them go to the client.
    fn mcp_set_rule(&self, toml: &str, without_secrets: Option<&str>, dry: bool) -> Result<Value, String> {
        let call = |toml: &str, dry| self.mcp_gate_call(GateCall::SetRule { toml: toml.to_string(), presence_ok: false, dry });
        let err = match (call(toml, dry), without_secrets) {
            (Err(e), Some(plain)) if e != Self::ERR_GATE_PRESENCE => (e, plain),
            (res, _) => return res,
        };
        let safe = call(err.1, true).err().unwrap_or_default();
        let lines: Vec<&str> = err.0.lines().filter(|l| safe.lines().any(|s| s == *l)).collect();
        Err(if lines.is_empty() { Self::ERR_GATE_SECRET_INVALID.to_string() } else { lines.join("\n") })
    }

    fn mcp_gate_outside_prepare(&self, tool: &str, args: &Map<String, Value>) -> Result<GateOutPrep, String> {
        let payload = match args.get("payload") {
            None | Some(Value::Null) => None,
            Some(v) => super::validate_outside_payload(&v.to_string()).map_err(str::to_string)?,
        };
        if tool == "gate_emit" {
            let name = args
                .get("message")
                .and_then(Value::as_str)
                .filter(|m| super::valid_gate_message_name(m))
                .ok_or("Give the message name (letters, digits, _ . - :, up to 64).")?;
            return Ok(GateOutPrep {
                detail: with_payload(mcp_prompt::fill(mcp_prompt::DETAIL_SEND, name), payload.as_ref()),
                name: name.to_string(),
                payload,
                no_ask: false,
            });
        }
        let rule = args
            .get("rule")
            .and_then(Value::as_str)
            .filter(|r| gate_rule_name_ok(r))
            .ok_or(Self::ERR_GATE_RULE_NAME)?;
        let v = self.mcp_gate_call(GateCall::RuleMcp { rule: rule.to_string() })?;
        if !v.get("exists").and_then(Value::as_bool).unwrap_or(false) {
            return Err("No such rule.".to_string());
        }
        Ok(GateOutPrep {
            detail: with_payload(mcp_prompt::fill(mcp_prompt::DETAIL_RUN, rule), payload.as_ref()),
            name: rule.to_string(),
            payload,
            no_ask: v.get("mcp").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    fn mcp_gate_prepare(&self, tool: &str, args: &Map<String, Value>, client: &str) -> Result<GatePrep, String> {
        let mut without_secrets = None;
        let control;
        let (v, rule, toml) = if tool == "gate_set" {
            let toml = args
                .get("toml")
                .and_then(Value::as_str)
                .filter(|t| !t.trim().is_empty())
                .ok_or("Give the rule as TOML in \"toml\" (one [[rule]]).")?;
            if toml.len() > GATE_RULE_MAX_BYTES {
                return Err("This rule is too large (limit 60 KB).".to_string());
            }
            let (mut named, mut toml) = (None, toml.to_string());
            let mut marked = None;
            if rule_assist::has_placeholder(&toml) || self.mcp_folder_hidden(&toml) {
                let (name, full, plain) = self.mcp_fill_secrets(client, &toml)?;
                marked = Some(rule_assist::with_marks(&toml));
                (named, toml, without_secrets) = (Some(name), full, Some(plain));
            }
            let v = self.mcp_set_rule(&toml, without_secrets.as_deref(), true)?;
            if named.is_some_and(|n| v.get("rule").and_then(Value::as_str) != Some(n.as_str())) {
                return Err(Self::ERR_GATE_SECRET_UNKNOWN.to_string());
            }
            control = self.mcp_change(String::new(), Some(toml.clone()), marked)?;
            (v, String::new(), toml)
        } else {
            let rule = args
                .get("rule")
                .and_then(Value::as_str)
                .filter(|r| gate_rule_name_ok(r))
                .ok_or(Self::ERR_GATE_RULE_NAME)?;
            let v = self.mcp_gate_call(GateCall::DeleteRule { rule: rule.to_string(), presence_ok: false, dry: true })?;
            control = self.mcp_change(rule.to_string(), None, None)?;
            (v, rule.to_string(), String::new())
        };
        if control || v.get("needsPresence").and_then(Value::as_bool).unwrap_or(false) {
            return Err(Self::ERR_GATE_PRESENCE.to_string());
        }
        let name = v.get("rule").and_then(Value::as_str).unwrap_or(&rule).to_string();
        let old = v.get("old").and_then(Value::as_str);
        let new = v.get("new").and_then(Value::as_str);
        let same_meaning = v.get("sameMeaning").and_then(Value::as_bool).unwrap_or(false);
        if tool == "gate_set" && old.is_some() && old.map(str::trim) == new.map(str::trim) {
            return Err(Self::ERR_GATE_NOTHING.to_string());
        }
        let head = match (tool, old.is_some()) {
            ("gate_delete", _) => mcp_prompt::DETAIL_DELETE,
            (_, true) => mcp_prompt::DETAIL_CHANGE,
            _ => mcp_prompt::DETAIL_ADD,
        };
        let head = mcp_prompt::fill(head, &name);
        let diff = gate_diff(old, new, same_meaning).ok_or(Self::ERR_GATE_DIFF)?;
        Ok(GatePrep { rule: name, toml, without_secrets, detail: format!("{head}\n{diff}") })
    }

    pub const ERR_GATE_DIFF: &'static str = "This change is too large to show for approval. Split the rule into smaller rules.";

    pub const ERR_GATE_NOTHING: &'static str = "Nothing to change: the rule is already exactly like this.";
    pub const ERR_IMAGES_UNCHECKED: &'static str = "Images are sent only after on-screen text reading has checked them, and it is off, not installed or failed.";
    pub const ERR_CLIENT_GONE: &'static str = "The client disconnected before the images were sent.";
    pub const ERR_IMAGE_RATE: &'static str =
        "Too many images: at most 60 images per minute. Try again in a minute.";

    // PRIVACY: "Allow for 15 minutes" was given for the redaction of that moment, so any change of it ends the permission.
    fn mcp_note_redaction(&self) -> RedactionOptions {
        let now = RedactionOptions::from_privacy(&self.live().privacy);
        let mut seen = self.mcp_redaction.lock().unwrap_or_else(|e| e.into_inner());
        if seen.replace(now).is_some_and(|before| before != now) {
            self.mcp_gate.clear_temporary();
        }
        now
    }

    fn mcp_image_width(&self) -> i32 {
        if self.live().mcp.full_images {
            FULL_IMAGE_MAX_WIDTH
        } else {
            crate::ai::chat_share::ChatShareGate::IMAGE_WIDTH
        }
    }

    fn mcp_redacted_image(&self, id: &str, ct: &CancelToken) -> Option<ThumbData> {
        if (self.d.store)()?.is_withheld(id) {
            return None;
        }
        let width = self.mcp_image_width();
        let raw = if width > THUMB_MAX_WIDTH {
            let st = (self.d.store)()?;
            let kf = st.get_keyframe(id).ok().flatten()?;
            if kf.width > FULL_IMAGE_MAX_WIDTH {
                self.d.thumbnailer.get_thumb(id, THUMB_MAX_WIDTH, ct)?
            } else {
                self.d.thumbnailer.transcode(kf, "jpeg")
            }
        } else {
            self.d.thumbnailer.get_thumb(id, width, ct)?
        };
        self.mcp_redact(id, raw, ct)
    }

    // PRIVACY: fail closed and return None unless the redactor succeeds and marks out.redacted == true; unredacted images never leave via MCP.
    fn mcp_redact(&self, id: &str, raw: ThumbData, ct: &CancelToken) -> Option<ThumbData> {
        if raw.bytes.is_empty() {
            return None;
        }
        let redactor = self.d.redactor.as_ref()?;
        let out = redactor
            .redact(id, outgoing(raw), ct)
            .map_err(|e| Log::warn(&format!("MCP image redaction failed ({e})")))
            .ok()?;
        checked_thumb(id, out)
    }

    // PRIVACY: same rule as mcp_redact; a live picture is refused with its reason when its text is explicit or could not be checked.
    fn mcp_redact_live(&self, scene: &crate::ai::cloud_describer::LiveScene, raw: ThumbData, ct: &CancelToken) -> Result<Option<ThumbData>, String> {
        let Some(redactor) = self.d.redactor.as_ref().filter(|_| !raw.bytes.is_empty()) else {
            return Ok(None);
        };
        match redactor.redact_live(scene, outgoing(raw), ct) {
            Ok(out) => Ok(checked_thumb("now", out)),
            Err(crate::ai::cloud_describer::DescribeError::Refused(why)) => Err(why.to_string()),
            Err(e) => {
                Log::warn(&format!("MCP image redaction failed ({e})"));
                Ok(None)
            }
        }
    }

    fn mcp_images_for(
        &self,
        s: &mut ClientSession,
        metas: Vec<(String, Value)>,
        ct: &CancelToken,
    ) -> Result<Value, String> {
        let client = self.mcp_client_of(s);
        if !self.mcp_gate.take_images(&client, metas.len()) {
            return Err(Self::ERR_IMAGE_RATE.to_string());
        }
        const REPLY_IMAGE_BUDGET: usize = 12 * 1024 * 1024;
        let lock_ct = self.lock_token(s.kind);
        let peer = s.peer.clone();
        let hung_up = || ct.is_cancelled() || peer.as_ref().is_some_and(PipeStream::peer_gone);
        let mut items = Vec::new();
        let mut skipped = 0usize;
        let mut bytes = 0usize;
        for (id, mut meta) in metas {
            if hung_up() {
                return Err(Self::ERR_CLIENT_GONE.to_string());
            }
            if lock_ct.is_cancelled() || self.is_locked(s.kind) {
                return Err(Self::ERR_TOOL_LOCKED.to_string());
            }
            if bytes >= REPLY_IMAGE_BUDGET {
                skipped += 1;
                continue;
            }
            match self.mcp_redacted_image(&id, ct) {
                Some(img) => {
                    let v = json!(img);
                    let n = v.to_string().len();
                    if bytes + n > REPLY_IMAGE_BUDGET {
                        bytes = REPLY_IMAGE_BUDGET;
                        skipped += 1;
                        continue;
                    }
                    bytes += n;
                    meta["image"] = v;
                    items.push(meta);
                }
                None => skipped += 1,
            }
        }
        if lock_ct.is_cancelled() || self.is_locked(s.kind) {
            return Err(Self::ERR_TOOL_LOCKED.to_string());
        }
        if hung_up() {
            return Err(Self::ERR_CLIENT_GONE.to_string());
        }
        crate::ipc::image_budget::ImageBudget::note(bytes);
        self.audit(
            s,
            &format!("mcp images ({})", client.label()),
            items.len() as i32,
            "",
        );
        Ok(json!({ "items": items, "skipped": skipped }))
    }

    fn mcp_get_images(
        &self,
        s: &mut ClientSession,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        args: &Map<String, Value>,
        ct: &CancelToken,
    ) -> Result<Value, String> {
        let Some(store) = (self.d.store)() else {
            return Err(self.not_open_error().to_string());
        };
        let mut rows = store
            .timeline(from, to, PERIOD_ROWS)
            .map_err(|_| Self::ERR_INTERNAL.to_string())?;
        rows.retain(|c| c.kind == CaptureKind::Screen && c.has_thumb);
        store.keep_shareable(&mut rows, |c| &c.id);
        if let Some(app) = args.get("app").and_then(Value::as_str) {
            let want = app.to_lowercase();
            rows.retain(|c| c.app.to_lowercase().contains(&want));
        }
        rows.reverse();
        let picked = spread(&rows, MAX_IMAGES_PER_CALL);
        let metas = picked
            .into_iter()
            .map(|c| (c.id.clone(), meta_json(c)))
            .collect();
        self.mcp_images_for(s, metas, ct)
    }

    fn mcp_app_screenshot(
        &self,
        s: &mut ClientSession,
        args: &Map<String, Value>,
        ct: &CancelToken,
    ) -> Result<Value, String> {
        let Some(app) = args
            .get("app")
            .and_then(Value::as_str)
            .filter(|a| !a.trim().is_empty())
        else {
            return Err("Missing app.".to_string());
        };
        let at = match args.get("at") {
            None => self.now(),
            Some(v) => v.as_str().and_then(Self::try_iso).ok_or("Invalid at.")?,
        };
        let Some(store) = (self.d.store)() else {
            return Err(self.not_open_error().to_string());
        };
        let want = app.to_lowercase();
        let mut rows = store
            .timeline(
                at - MAX_PERIOD,
                at + ChronoDuration::milliseconds(1),
                PERIOD_ROWS,
            )
            .map_err(|_| Self::ERR_INTERNAL.to_string())?;
        store.keep_shareable(&mut rows, |c| &c.id);
        let Some(hit) = rows.iter().find(|c| {
            c.kind == CaptureKind::Screen && c.has_thumb && c.app.to_lowercase().contains(&want)
        }) else {
            return Err(
                "No stored screenshot of that app in the 24 hours before that time.".into(),
            );
        };
        self.mcp_images_for(s, vec![(hit.id.clone(), meta_json(hit))], ct)
    }

    fn mcp_capture_now(
        &self,
        s: &mut ClientSession,
        args: &Map<String, Value>,
        ct: &CancelToken,
    ) -> Result<Value, String> {
        let Some(app) = args
            .get("app")
            .and_then(Value::as_str)
            .filter(|a| !a.trim().is_empty())
        else {
            return Err("Missing app.".to_string());
        };
        let client = self.mcp_client_of(s);
        if !self.mcp_gate.take_images(&client, 1) {
            return Err(Self::ERR_IMAGE_RATE.to_string());
        }
        let lock_ct = self.lock_token(s.kind);
        let (raw, scene) = self.d.agent.mcp_capture_app(app, ct).map_err(|e| match e {
            crate::traits::AgentError::NotSupported => {
                "Capturing an app now is not available.".to_string()
            }
            other => other.to_string(),
        })?;
        let img = self
            .mcp_redact_live(&scene, raw, ct)?
            .ok_or_else(|| Self::ERR_IMAGES_UNCHECKED.to_string())?;
        if lock_ct.is_cancelled() || self.is_locked(s.kind) {
            return Err(Self::ERR_TOOL_LOCKED.to_string());
        }
        crate::ipc::image_budget::ImageBudget::note(img.bytes.len());
        self.audit(
            s,
            &format!("mcp capture_app_now ({})", client.label()),
            1,
            "",
        );
        Ok(
            json!({ "items": [ { "app": app, "ts": br_contracts::utc_timestamp::format_utc(&self.now()), "image": img } ], "skipped": 0 }),
        )
    }

    fn mcp_replay_frames(
        &self,
        s: &mut ClientSession,
        args: &Map<String, Value>,
        ct: &CancelToken,
    ) -> Result<Value, String> {
        let Some(id) = args
            .get("id")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty() && v.len() <= 64 && !v.chars().any(char::is_whitespace))
        else {
            return Err("Missing or bad id.".to_string());
        };
        let count = match args.get("count") {
            None => MAX_IMAGES_PER_CALL,
            Some(v) => match v.as_u64() {
                Some(n) if n >= 1 => (n as usize).min(MAX_IMAGES_PER_CALL),
                _ => return Err("Invalid count.".to_string()),
            },
        };
        let Some(store) = (self.d.store)() else {
            return Err(self.not_open_error().to_string());
        };
        let mut frames = store
            .replay_frame_ids(id)
            .map_err(|_| Self::ERR_INTERNAL.to_string())?;
        store.keep_shareable(&mut frames, |f| &f.0);
        if frames.is_empty() {
            return Err("Not found, or the replay has no stored frames.".to_string());
        }
        let metas = spread(&frames, count)
            .into_iter()
            .map(|(fid, off)| (fid.clone(), json!({ "id": fid, "offsetMs": off })))
            .collect();
        self.mcp_images_for(s, metas, ct)
    }

    fn mcp_settings_patch(&self, args: &Map<String, Value>) -> Result<Value, String> {
        let Some(Value::Object(patch)) = args.get("settings") else {
            return Err("Give settings as {\"group\":{\"key\":value}}.".to_string());
        };
        if patch.is_empty() {
            return Err("No settings given.".to_string());
        }
        let cur = serde_json::to_value(self.settings()).map_err(|e| e.to_string())?;
        for (group, keys) in patch {
            let Value::Object(keys) = keys else {
                return Err(format!("{group}: give an object of keys."));
            };
            for (key, value) in keys {
                let full = format!("{group}.{key}");
                let old = &cur[group.as_str()][key.as_str()];
                if old.is_null() {
                    return Err(format!("Unknown setting {full}."));
                }
                let int = value.as_i64();
                let ok = match (group.as_str(), key.as_str()) {
                    ("capture", "intervalMs") => int.is_some_and(|n| (500..=10_000).contains(&n)),
                    ("capture", "maxWidth") => int.is_some_and(|n| n >= 640),
                    ("capture", "eventTriggers") => true,
                    ("replay", k) => matches!(
                        k,
                        "seconds" | "fps" | "bitrateKbps" | "resolution" | "scalePercent" | "notify"
                            | "layout" | "sampleSeconds"
                    ),
                    ("audio", "system" | "mic") => value == &Value::Bool(false),
                    ("audio", "language" | "maxSegmentS") => true,
                    ("ui", k) => matches!(k, "theme" | "catppuccinAccent"),
                    ("retention", "progressiveAfterDays") => {
                        int.zip(old.as_i64()).is_some_and(|(n, o)| o != 0 && n >= o)
                    }
                    ("retention", _) => int.zip(old.as_i64()).is_some_and(|(n, o)| n >= o),
                    ("privacy", k) => k.starts_with("redact") && value == &Value::Bool(true),
                    _ => false,
                };
                if !ok {
                    return Err(format!("change_settings may not change {full}."));
                }
            }
        }
        Ok(Value::Object(patch.clone()))
    }

    fn mcp_settings_detail(&self, patch: &Value) -> String {
        let cur = serde_json::to_value(self.settings()).unwrap_or(Value::Null);
        let mut out = String::from(mcp_prompt::DETAIL_SETTINGS);
        if let Value::Object(groups) = patch {
            for (group, keys) in groups {
                if let Value::Object(keys) = keys {
                    for (key, value) in keys {
                        let old = &cur[group.as_str()][key.as_str()];
                        out.push_str(&format!("\n  {group}.{key}: {old} -> {value}"));
                    }
                }
            }
        }
        out
    }

    fn mcp_period(&self, args: &Map<String, Value>) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let from = Self::try_iso(args.get("from")?.as_str()?)?;
        let to = match args.get("to") {
            None => self.now(),
            Some(v) => Self::try_iso(v.as_str()?)?,
        };
        (from < to && to - from <= MAX_PERIOD).then_some((from, to))
    }

    fn mcp_max_results(&self) -> usize {
        self.settings().ipc.max_results.max(1) as usize
    }

    fn mcp_app_tools(
        &self,
        s: &ClientSession,
        tool: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        args: &Map<String, Value>,
    ) -> Result<Value, String> {
        let Some(store) = (self.d.store)() else {
            return Err(self.not_open_error().to_string());
        };
        let mut rows = store
            .timeline(from, to, PERIOD_ROWS)
            .map_err(|_| Self::ERR_INTERNAL.to_string())?;
        rows.retain(|c| c.kind == CaptureKind::Screen);
        store.keep_shareable(&mut rows, |c| &c.id);
        rows.reverse();
        let interval = i64::from(self.settings().capture.interval_ms.max(500));
        let mut spans = build_spans(&rows, to, interval);
        let max = self.mcp_max_results();
        let value = if tool == "app_timeline" {
            if let Some(app) = args.get("app").and_then(Value::as_str) {
                let want = app.to_lowercase();
                spans.retain(|sp| sp.app.to_lowercase().contains(&want));
            }
            let truncated = spans.len() > max;
            spans.truncate(max);
            for sp in &mut spans {
                sp.title = BasicTextRedactor::mask(&sp.title);
                sp.site = BasicTextRedactor::mask(&sp.site);
            }
            json!({ "items": spans, "truncated": truncated })
        } else {
            let mut uses = app_uses(&spans);
            let truncated = uses.len() > max;
            uses.truncate(max);
            json!({ "items": uses, "truncated": truncated })
        };
        let n = value["items"].as_array().map_or(0, Vec::len);
        self.audit(s, &format!("mcp {tool}"), n as i32, "");
        Ok(value)
    }

    fn mcp_transcript(
        &self,
        s: &ClientSession,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        args: &Map<String, Value>,
    ) -> Result<Value, String> {
        let source = match args.get("source").and_then(Value::as_str) {
            None | Some("all") => None,
            Some(v @ ("mic" | "system")) => Some(v),
            Some(_) => return Err("source must be mic, system or all.".to_string()),
        };
        let Some(store) = (self.d.store)() else {
            return Err(self.not_open_error().to_string());
        };
        let max = self.mcp_max_results();
        let mut lines = store
            .transcript(from, to, PERIOD_ROWS)
            .map_err(|_| Self::ERR_INTERNAL.to_string())?;
        if let Some(src) = source {
            lines.retain(|l| l.source == src);
        }
        let truncated = lines.len() > max;
        lines.truncate(max);
        for l in &mut lines {
            l.text = BasicTextRedactor::mask(&l.text);
        }
        self.audit(s, "mcp get_transcript", lines.len() as i32, "");
        Ok(json!({ "items": lines, "truncated": truncated }))
    }

    fn mcp_list_replays(&self, s: &ClientSession) -> Result<Value, String> {
        let mut clips = self.d.agent.list_replays();
        clips.sort_by_key(|c| std::cmp::Reverse(c.ts));
        let max = self.mcp_max_results();
        let truncated = clips.len() > max;
        clips.truncate(max);
        let store = (self.d.store)();
        let items: Vec<McpReplay> = clips
            .into_iter()
            .map(|c| {
                let start = c.ts - ChronoDuration::milliseconds(i64::from(c.duration_ms));
                let app = store
                    .as_ref()
                    .and_then(|st| st.timeline(start, c.ts, 2_000).ok())
                    .map(|rows| dominant_app(&rows))
                    .unwrap_or_default();
                McpReplay {
                    id: c.id,
                    ts: c.ts,
                    duration_ms: c.duration_ms,
                    app,
                }
            })
            .collect();
        self.audit(s, "mcp list_replays", items.len() as i32, "");
        Ok(json!({ "items": items, "truncated": truncated }))
    }

    fn mcp_neighbors(&self, s: &ClientSession, args: &Map<String, Value>) -> Result<Value, String> {
        let Some(id) = args
            .get("id")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty() && v.len() <= 64 && !v.chars().any(char::is_whitespace))
        else {
            return Err("Missing or bad id.".to_string());
        };
        let count = match args.get("count") {
            None => 5,
            Some(v) => match v.as_i64() {
                Some(n) if n >= 1 => n.min(self.mcp_max_results() as i64) as i32,
                _ => return Err("Invalid count.".to_string()),
            },
        };
        let Some(store) = (self.d.store)() else {
            return Err(self.not_open_error().to_string());
        };
        match store.neighbors(id, count) {
            Ok(Some((mut before, mut after))) => {
                store.keep_shareable(&mut before, |c| &c.id);
                store.keep_shareable(&mut after, |c| &c.id);
                before.iter_mut().chain(&mut after).for_each(mask_meta);
                self.audit(
                    s,
                    "mcp capture_neighbors",
                    (before.len() + after.len()) as i32,
                    "",
                );
                Ok(json!({ "before": before, "after": after }))
            }
            Ok(None) => Err("Not found.".to_string()),
            Err(e) => {
                Log::warn_err("capture_neighbors failed", &e.to_string());
                Err(Self::ERR_INTERNAL.to_string())
            }
        }
    }
}

const MAX_IMAGES_PER_CALL: usize = 20;
const THUMB_MAX_WIDTH: i32 = 1280;
const FULL_IMAGE_MAX_WIDTH: i32 = 2048;

fn spread<T>(list: &[T], n: usize) -> Vec<&T> {
    if list.len() <= n {
        return list.iter().collect();
    }
    if n <= 1 {
        return list.first().into_iter().collect();
    }
    (0..n)
        .map(|i| &list[i * (list.len() - 1) / (n - 1)])
        .collect()
}

fn meta_json(c: &br_contracts::CaptureMeta) -> Value {
    json!({ "id": c.id, "ts": br_contracts::utc_timestamp::format_utc(&c.ts), "app": c.app, "title": BasicTextRedactor::mask(&c.title) })
}

fn mask_meta(c: &mut CaptureMeta) {
    c.title = BasicTextRedactor::mask(&c.title);
    c.site = BasicTextRedactor::mask(&c.site);
}

// PRIVACY: an MCP client can hand the text to any AI service, so it gets the same masking as AI Ask whatever the user's switches are.
pub(super) fn mask_detail(d: &mut CaptureDetail) {
    d.title = BasicTextRedactor::mask(&d.title);
    d.text = BasicTextRedactor::mask(&d.text);
    d.site = BasicTextRedactor::mask(&d.site);
}

pub(super) fn mask_hits(store: &EncryptedStore, resp: &mut SearchResponse, max_bytes: usize) {
    for h in &mut resp.results {
        h.snippet = match store.get(&h.id) {
            Ok(Some(d)) => mask_snippet(&h.snippet, &h.title, &d.text),
            _ => String::new(),
        };
        h.title = BasicTextRedactor::mask(&h.title);
        h.site = BasicTextRedactor::mask(&h.site);
    }
    if EncryptedStore::trim_search_hits(&mut resp.results, resp.took_ms, max_bytes).unwrap_or(false) {
        resp.truncated = true;
        resp.has_more = true;
    }
    resp.count = resp.results.len() as i32;
}

fn mask_snippet(snippet: &str, title: &str, text: &str) -> String {
    let head = if snippet.starts_with('…') { "…" } else { "" };
    let inner = snippet.strip_prefix('…').unwrap_or(snippet);
    let (inner, tail) = inner.strip_suffix('…').map_or((inner, ""), |i| (i, "…"));
    let found = [title, text].into_iter().find_map(|full| full.find(inner).map(|at| (full, at)));
    match found {
        Some((full, at)) => {
            // PRIVACY: the text around the snippet is checked too, cut only at spaces, so a value that starts before the snippet stays hidden in it.
            let end = at + inner.len();
            let near = full.floor_char_boundary(at.saturating_sub(SNIPPET_CONTEXT_BYTES));
            let from = full[..near].rfind(char::is_whitespace).unwrap_or(0);
            let near = full.ceil_char_boundary(end + SNIPPET_CONTEXT_BYTES);
            let to = full[near..].find(char::is_whitespace).map_or(full.len(), |n| near + n);
            format!("{head}{}{tail}", BasicTextRedactor::mask_part(&full[from..to], at - from, end - from))
        }
        None => BasicTextRedactor::mask(text).chars().take(MASKED_SNIPPET_CHARS).collect(),
    }
}

fn patch_keys(patch: &Value) -> String {
    let mut keys = Vec::new();
    if let Some(groups) = patch.as_object() {
        for (g, v) in groups {
            if let Some(o) = v.as_object() {
                keys.extend(o.keys().map(|k| format!("{g}.{k}")));
            }
        }
    }
    keys.join(", ")
}

fn set_claim(s: &mut ClientSession, name: &str) {
    let clean: String = mcp_prompt::plain_name(name).chars().take(80).collect();
    s.mcp_claim = (!clean.trim().is_empty()).then(|| clean.trim().to_string());
    if let Some(c) = s.mcp_client.as_mut() {
        c.claim = s.mcp_claim.clone();
    }
}

pub(crate) fn build_spans(
    rows: &[br_contracts::CaptureMeta],
    period_end: DateTime<Utc>,
    interval_ms: i64,
) -> Vec<AppSpan> {
    let mut spans: Vec<AppSpan> = Vec::new();
    let mut last_ts: Option<DateTime<Utc>> = None;
    for c in rows {
        if let (Some(prev), Some(sp)) = (last_ts, spans.last_mut()) {
            let gap = (c.ts - prev).num_milliseconds();
            sp.to = if gap <= SPAN_GAP_MS {
                c.ts
            } else {
                prev + ChronoDuration::milliseconds(interval_ms)
            };
            let same = sp.app == c.app && sp.title == c.title && sp.site == c.site;
            if same && gap <= SPAN_GAP_MS {
                sp.captures += 1;
                last_ts = Some(c.ts);
                continue;
            }
        }
        spans.push(AppSpan {
            app: c.app.clone(),
            title: c.title.clone(),
            site: c.site.clone(),
            from: c.ts,
            to: c.ts,
            captures: 1,
            first_id: c.id.clone(),
        });
        last_ts = Some(c.ts);
    }
    if let (Some(prev), Some(sp)) = (last_ts, spans.last_mut()) {
        sp.to = (prev + ChronoDuration::milliseconds(interval_ms)).min(period_end.max(prev));
    }
    spans
}

pub(crate) fn app_uses(spans: &[AppSpan]) -> Vec<AppUse> {
    let mut by_app: HashMap<&str, AppUse> = HashMap::new();
    for sp in spans {
        let secs = (sp.to - sp.from).num_seconds().max(0);
        by_app
            .entry(sp.app.as_str())
            .and_modify(|u| {
                u.seconds += secs;
                u.first = u.first.min(sp.from);
                u.last = u.last.max(sp.to);
            })
            .or_insert(AppUse {
                app: sp.app.clone(),
                seconds: secs,
                first: sp.from,
                last: sp.to,
            });
    }
    let mut list: Vec<AppUse> = by_app.into_values().collect();
    list.sort_by(|a, b| b.seconds.cmp(&a.seconds).then_with(|| a.app.cmp(&b.app)));
    list
}

fn dominant_app(rows: &[br_contracts::CaptureMeta]) -> String {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for c in rows.iter().filter(|c| c.kind == CaptureKind::Screen) {
        *counts.entry(c.app.as_str()).or_default() += 1;
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
        .map(|(app, _)| app.to_string())
        .unwrap_or_default()
}

const GATE_DOCS: &str = include_str!("../../../../../../docs/system/recall-gate/code.mcp.md");
const GATE_RULE_MAX_BYTES: usize = 60 * 1024;

#[derive(Default)]
struct GatePrep {
    rule: String,
    toml: String,
    without_secrets: Option<String>,
    detail: String,
}

fn rule_name_of(toml: &str) -> Option<String> {
    let mut lines = toml.lines().map(str::trim).skip_while(|l| !l.starts_with("[[")).skip(1);
    let value = lines.by_ref().take_while(|l| !l.starts_with('[')).find_map(|l| {
        let (key, value) = l.split_once('=')?;
        (key.trim() == "name").then(|| value.trim())
    })?;
    if let Some(v) = value.strip_prefix('\'') {
        return Some(v.split_once('\'')?.0.to_string());
    }
    serde_json::Deserializer::from_str(value).into_iter::<String>().next()?.ok()
}

#[derive(Default)]
struct GateOutPrep {
    name: String,
    payload: Option<Value>,
    detail: String,
    no_ask: bool,
}

const PAYLOAD_PREVIEW_CHARS: usize = 300;

fn with_payload(detail: String, payload: Option<&Value>) -> String {
    let Some(p) = payload else {
        return detail;
    };
    let text = p.to_string();
    let mut shown: String = text
        .chars()
        .take(PAYLOAD_PREVIEW_CHARS)
        .map(|c| match c {
            '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => '?',
            _ => c,
        })
        .collect();
    if text.chars().count() > PAYLOAD_PREVIEW_CHARS {
        shown.push_str("...");
    }
    format!("{detail}\n{shown}")
}

const GATE_DIFF_CONTEXT: usize = 2;
const GATE_DIFF_MAX_LINES: usize = 4000;
const GATE_DIFF_MAX_CELLS: usize = 1_000_000;
const GATE_STEP_COMMON_KEYS: [&str; 6] = ["id", "if", "between", "timeout", "retry", "on_error"];

fn gate_line_labels(lines: &[&str]) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len());
    let mut table = String::from("[[rule]]");
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut step_kind: Option<String> = None;
    let mut in_step = false;
    for l in lines {
        let t = l.trim();
        if t.starts_with('[') {
            let array = t.starts_with("[[");
            let name = t.trim_start_matches('[').trim_end_matches(']').trim().to_string();
            if array {
                let n = {
                    let c = counts.entry(name.clone()).or_insert(0);
                    *c += 1;
                    *c
                };
                if name == "rule" {
                    counts.retain(|k, _| k == "rule");
                }
                table = format!("[[{name}]] {}", n);
            } else {
                table = format!("[{name}]");
            }
            in_step = array && name == "rule.step";
            step_kind = None;
        } else if in_step && step_kind.is_none()
            && let Some((k, _)) = t.split_once('=')
        {
            let k = k.trim();
            if !GATE_STEP_COMMON_KEYS.contains(&k) && !k.is_empty() && !k.starts_with('#') {
                step_kind = Some(k.to_string());
            }
        }
        out.push(match (&step_kind, in_step) {
            (Some(k), true) => format!("{table} ({k})"),
            _ => table.clone(),
        });
    }
    out
}

fn gate_ordered_ops<'a>(a: &[&'a str], b: &[&'a str]) -> Option<Vec<(char, usize, usize)>> {
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let n = a.len() - prefix - suffix;
    let m = b.len() - prefix - suffix;
    let cells = n.checked_add(1)?.checked_mul(m.checked_add(1)?)?;
    if cells > GATE_DIFF_MAX_CELLS {
        return None;
    }
    let width = m + 1;
    let mut lcs = vec![0u32; cells];
    let ma = &a[prefix..prefix + n];
    let mb = &b[prefix..prefix + m];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i * width + j] = if ma[i] == mb[j] {
                lcs[(i + 1) * width + j + 1] + 1
            } else {
                lcs[(i + 1) * width + j].max(lcs[i * width + j + 1])
            };
        }
    }
    let mut ops = Vec::with_capacity(prefix + n + m + suffix);
    for k in 0..prefix {
        ops.push((' ', k, k));
    }
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && ma[i] == mb[j] {
            ops.push((' ', prefix + i, prefix + j));
            i += 1;
            j += 1;
        } else if j < m && (i == n || lcs[i * width + j + 1] >= lcs[(i + 1) * width + j]) {
            ops.push(('+', prefix + i, prefix + j));
            j += 1;
        } else {
            ops.push(('-', prefix + i, prefix + j));
            i += 1;
        }
    }
    for k in 0..suffix {
        ops.push((' ', a.len() - suffix + k, b.len() - suffix + k));
    }
    Some(ops)
}

pub fn gate_diff(old: Option<&str>, new: Option<&str>, same_meaning: bool) -> Option<String> {
    let a: Vec<&str> = old.unwrap_or("").lines().filter(|l| !l.trim().is_empty()).collect();
    let b: Vec<&str> = new.unwrap_or("").lines().filter(|l| !l.trim().is_empty()).collect();
    if a.len() > GATE_DIFF_MAX_LINES || b.len() > GATE_DIFF_MAX_LINES {
        return None;
    }
    let ops = gate_ordered_ops(&a, &b)?;
    let la = gate_line_labels(&a);
    let lb = gate_line_labels(&b);
    let changed: Vec<bool> = ops.iter().map(|o| o.0 != ' ').collect();
    let near = |k: usize| {
        let lo = k.saturating_sub(GATE_DIFF_CONTEXT);
        let hi = (k + GATE_DIFF_CONTEXT).min(ops.len().saturating_sub(1));
        (lo..=hi).any(|x| changed[x])
    };
    let mut out: Vec<String> = Vec::new();
    let mut last_label: Option<String> = None;
    let mut last_shown: Option<usize> = None;
    for (k, &(op, i, j)) in ops.iter().enumerate() {
        if !near(k) {
            continue;
        }
        let label = match op {
            '-' => la.get(i).cloned().unwrap_or_default(),
            _ => lb.get(j).cloned().unwrap_or_default(),
        };
        let gap = last_shown.is_some_and(|p| k > p + 1);
        if gap || last_label.as_deref() != Some(label.as_str()) {
            if gap {
                out.push("...".to_string());
            }
            out.push(format!("@@ {label}"));
            last_label = Some(label);
        }
        let text = match op {
            '-' => a[i],
            _ => b[j],
        };
        out.push(format!("{op} {text}"));
        last_shown = Some(k);
    }
    let mut head = String::new();
    if out.is_empty() && !same_meaning {
        head.push_str("Warning: the text looks the same, but the rule changed (for example steps moved or keys were reordered). Check the full rule below.\n");
    } else if !out.is_empty() && same_meaning && old.is_some() {
        head.push_str("Only the formatting changes; the rule works the same.\n");
    }
    if out.is_empty() {
        out.push("(no line changes)".to_string());
    }
    let mut s = head + &out.join("\n");
    if let Some(n) = new.filter(|_| old.is_some()) {
        s.push_str("\n\nFull rule after the change:\n");
        s.push_str(n.trim_end());
    }
    Some(s)
}

fn outgoing(raw: ThumbData) -> OutgoingImage {
    OutgoingImage {
        bytes: raw.bytes,
        mime: raw.mime,
        width: raw.width,
        height: raw.height,
        redacted: false,
    }
}

fn checked_thumb(id: &str, out: OutgoingImage) -> Option<ThumbData> {
    out.redacted.then(|| ThumbData {
        id: id.to_string(),
        mime: out.mime,
        width: out.width,
        height: out.height,
        bytes: out.bytes,
    })
}
