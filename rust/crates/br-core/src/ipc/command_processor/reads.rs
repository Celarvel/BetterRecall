// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The question before another program reads the history (0.8.0), and the `read-access` verb of the window.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;

use br_contracts::mcp_tools::{MCP_TOOLS, McpApproval};
use br_contracts::{ReadClient, Settings};
use serde_json::json;
use zeroize::Zeroizing;

use super::{ClientSession, CommandProcessor, PipeKind, Reply, split_verb};
use crate::bypass::BypassToken;
use crate::cancel::CancelToken;
use crate::core_json::CoreJson;
use crate::crypto::PasswordCheck;
use crate::ipc::gate_callers::OutsideCaller;
use crate::ipc::mcp_gate::{
    KeepCheck, McpApprovalAnswer, McpApprovalReply, McpApprovalRequest, McpClientInfo,
};
use crate::ipc::pipe_stream::PipeStream;
use crate::ipc::read_access::{
    ERR_BLOCKED, ERR_DENIED, ERR_PENDING, ReadAccess, ReadSubject, ReadVerdict, TEXT_BLOCKED,
    TEXT_DENIED, TEXT_PAUSED, TEXT_PENDING, TEXT_UNKNOWN,
};
use crate::log::Log;
use crate::program_bypass::{AskKind, ProgramId};
use crate::settings_store::SettingsStore;
use crate::traits::GateCall;

const TOOL: &str = "read_history";
const ACTION: &str = "read your history";

pub(super) fn way_in_on(s: &Settings, mcp: bool) -> bool {
    if mcp { s.mcp.enabled } else { s.ipc.enabled || (s.gate.enabled && s.integrations.local_api) }
}

// PRIVACY: AI clients follow their own switch, so turning the bypass on for other programs does not open the history to an AI.
fn kind_of(who: &ReadSubject) -> AskKind {
    if who.mcp { AskKind::McpText } else { AskKind::ReadHistory }
}

fn verdict(access: &ReadAccess, settings: &SettingsStore, who: &ReadSubject) -> ReadVerdict {
    let (bypass, program) = (settings.bypass(), who.program());
    if bypass.is_blocked_now(program.as_ref()) {
        return ReadVerdict::Blocked;
    }
    let skips = bypass.covers(program.as_ref(), &kind_of(who)).is_some();
    access.verdict(who, &settings.current(), skips)
}

pub(super) fn may_read(access: &ReadAccess, settings: &SettingsStore, who: &ReadSubject) -> bool {
    matches!(verdict(access, settings, who), ReadVerdict::Allowed | ReadVerdict::Bypassed)
}

impl CommandProcessor {
    pub const USAGE_READ_ACCESS: &'static str = "Usage: read-access | read-access allow <id> | read-access remove <key> | read-access block <id or key> | read-access unblock <key> | read-access end <id> | read-access resume";
    pub const USAGE_PROGRAM_ASK: &'static str = "Usage: program-ask <id> | program-ask <id> allow | program-ask <id> block";
    pub const PAUSED_TITLE: &'static str = "BetterRecall stopped asking for 10 minutes";
    pub const PAUSED_BODY: &'static str = "3 questions about reading your history were denied or not answered. Programs you allowed keep working. You can allow others in Settings.";
    pub const ERR_NOT_LASTING: &'static str = "BetterRecall cannot recognize this program later, so it cannot always be allowed. You can allow it for 15 minutes when BetterRecall asks. Remove it from the list to be asked again.";
    pub const ALWAYS_HELLO_MESSAGE: &'static str = "Confirm it is you to always allow this program";

    // LOCK: a weak link, so an open question never keeps the processor alive.
    pub fn attach(self: &Arc<Self>) {
        let _ = self.me.set(Arc::downgrade(self));
    }

    pub(super) fn read_subject(&self, s: &ClientSession) -> ReadSubject {
        let process = s.created.map(|c| format!("process:{}:{c}", s.pid));
        if s.kind == PipeKind::Mcp {
            let mut info = s.mcp_client.clone().unwrap_or_else(|| self.d.agent.mcp_client(s.pid));
            info.claim = s.mcp_claim.clone();
            return ReadSubject::new(info, process, "", false, true);
        }
        if let Some(known) = s.created.and_then(|c| self.read_access.known_process(s.pid, c)) {
            return known;
        }
        let OutsideCaller { info, image, process, via_cli, .. } =
            self.d.agent.gate_caller(s.pid, s.created, &s.image);
        let who = ReadSubject::new(info, process, &image, via_cli, false);
        if let Some(c) = s.created {
            self.read_access.remember_process(s.pid, c, &who);
        }
        who
    }

    // PRIVACY: every answer to another program that holds history goes through here. Only the window's pipe and BetterRecall's own rules pass without it.
    pub(super) fn read_refused(&self, s: &ClientSession, verb: &str, ct: &CancelToken) -> Option<Reply> {
        if s.kind == PipeKind::Ui || s.internal {
            return None;
        }
        let who = self.read_subject(s);
        let verdict = || verdict(&self.read_access, &self.d.settings, &who);
        let mut now = verdict();
        if who.mcp && matches!(now, ReadVerdict::Ask | ReadVerdict::Waiting) {
            if let Some(stopped) = self.ask_ai_client(s, &who, ct) {
                return Some(stopped);
            }
            now = verdict();
        }
        let label = who.info.label();
        let (code, text) = match now {
            ReadVerdict::Allowed => return None,
            ReadVerdict::Bypassed => {
                let by = self.d.settings.bypass().covers(who.program().as_ref(), &kind_of(&who));
                self.audit(s, &format!("{verb} bypass {} ({label})", by.unwrap_or("ended")), 1, "");
                return None;
            }
            ReadVerdict::Ask if !who.mcp => {
                self.ask_beside(s, &who);
                (ERR_PENDING, TEXT_PENDING)
            }
            ReadVerdict::Waiting if !who.mcp => (ERR_PENDING, TEXT_PENDING),
            ReadVerdict::Blocked => (ERR_BLOCKED, TEXT_BLOCKED),
            ReadVerdict::Unknown => (ERR_DENIED, TEXT_UNKNOWN),
            ReadVerdict::Paused => {
                self.read_access.hold(&who);
                (ERR_DENIED, TEXT_PAUSED)
            }
            ReadVerdict::Ask | ReadVerdict::Waiting | ReadVerdict::Denied => (ERR_DENIED, TEXT_DENIED),
        };
        let why = code.trim_start_matches("approval_");
        self.audit_http_throttled(s, &format!("{verb} refused {why} ({label})"));
        Some(if who.mcp { Reply::err(text) } else { Reply::err_code(code, text) })
    }

    // LOCK: MCP waits for the answer as for its other tools; the window's pipe and other programs are not held up.
    fn ask_ai_client(&self, s: &ClientSession, who: &ReadSubject, ct: &CancelToken) -> Option<Reply> {
        let epoch = self.pipe_lock_epoch.load(Ordering::SeqCst);
        let locked = || {
            self.pipe_lock_epoch.load(Ordering::SeqCst) != epoch
                || self.lock_error(PipeKind::Mcp).is_some()
        };
        let before = self.live().mcp.clone();
        let reads = || MCP_TOOLS.iter().filter(|t| t.approval == McpApproval::AskRead);
        let off = || {
            let now = self.live();
            (before.enabled && !now.mcp.enabled)
                || reads().any(|t| before.tool_on(t.name) && !now.mcp.tool_on(t.name))
        };
        let gone = || ct.is_cancelled() || s.peer.as_ref().is_some_and(PipeStream::peer_gone);
        {
            let _turn = self.read_turn.lock().unwrap_or_else(|e| e.into_inner());
            self.ask_if_needed(s, who, &|| gone() || locked() || off(), ct);
        }
        if locked() {
            Some(Reply::err(Self::ERR_TOOL_LOCKED))
        } else if off() {
            Some(Reply::err(Self::ERR_TOOL_TURNED_OFF))
        } else {
            gone().then(|| Reply::err(Self::ERR_TOOL_DENIED))
        }
    }

    // LOCK: the question runs on its own thread, so a program that waits for the user never holds a connection of the pipe or the localhost API.
    fn ask_beside(&self, s: &ClientSession, who: &ReadSubject) {
        let Some(me) = self.me.get().and_then(std::sync::Weak::upgrade) else {
            Log::warn("read approval: not ready to ask");
            return;
        };
        if !self.read_access.start_waiting(who) {
            return;
        }
        let (asked, mut session) = (who.clone(), ClientSession::new(s.kind, s.pid, s.image.clone()));
        session.http = s.http;
        let spawned = thread::Builder::new()
            .name("BetterRecall.ReadApproval".to_string())
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let epoch = me.pipe_lock_epoch.load(Ordering::SeqCst);
                    let ended = || {
                        me.pipe_lock_epoch.load(Ordering::SeqCst) != epoch
                            || me.lock_error(PipeKind::Public).is_some()
                            || !way_in_on(&me.settings(), false)
                    };
                    let _turn = me.read_turn.lock().unwrap_or_else(|e| e.into_inner());
                    let program = asked.program();
                    // PRIVACY: a bypass that started while this question was in the queue makes it needless.
                    if me.d.settings.bypass().covers(program.as_ref(), &kind_of(&asked)).is_some() {
                        return;
                    }
                    // PRIVACY: refusals of the windows before this one count for the queue too.
                    if me.read_access.paused() {
                        me.read_access.hold(&asked);
                    } else if verdict(&me.read_access, &me.d.settings, &asked) == ReadVerdict::Waiting
                    {
                        me.ask_now(&session, &asked, &ended, &CancelToken::none());
                    }
                }));
                me.read_access.stop_waiting(&asked);
                if res.is_err() {
                    Log::error("read approval failed (panic)");
                }
            });
        if spawned.is_err() {
            self.read_access.stop_waiting(who);
        }
    }

    // LOCK: the caller holds read_turn. The answer of the program before may have settled this one too.
    fn ask_if_needed(
        &self,
        s: &ClientSession,
        who: &ReadSubject,
        ended: &dyn Fn() -> bool,
        ct: &CancelToken,
    ) {
        if verdict(&self.read_access, &self.d.settings, who) == ReadVerdict::Ask
            && self.read_access.start_waiting(who)
        {
            self.ask_now(s, who, ended, ct);
        }
    }

    fn ask_now(
        &self,
        s: &ClientSession,
        who: &ReadSubject,
        ended: &dyn Fn() -> bool,
        ct: &CancelToken,
    ) {
        let bypass = self.d.settings.bypass();
        let ended = || ended() || !self.read_access.is_waiting(who);
        let approved = || bypass.note_approved(who.program().as_ref(), &who.info.display, kind_of(who));
        if ended() {
            self.read_access.stop_waiting(who);
            return;
        }
        let req = McpApprovalRequest {
            tool: TOOL,
            action: ACTION,
            approval: McpApproval::AskRead,
            client: who.info.clone(),
            detail: None,
            via_cli: who.via_cli,
            keep: self.keep_check(),
            pass_wait: None,
        };
        let (answer, sure) = self.ask_user(s, &req, &ended, ct);
        let label = who.info.label();
        let note = |what: &str, n: i32| self.audit(s, &format!("read-access {what} ({label})"), n, "");
        // PRIVACY: an answer that comes with a lock, a switched off way in or a closed connection decides nothing.
        if ended() {
            self.read_access.stop_waiting(who);
            return;
        }
        let allowed = match answer {
            a if !req.answers().contains(&a) => false,
            McpApprovalAnswer::For15Minutes => {
                self.read_access.allow_for_now(who);
                note("15 minutes", 1);
                true
            }
            McpApprovalAnswer::Always => {
                let saved = sure && !ended() && self.keep_reader(s, &who.info);
                note(if saved { "always" } else { "always not confirmed" }, i32::from(saved));
                self.read_access.stop_waiting(who);
                if saved {
                    self.read_access.resume();
                    approved();
                }
                return;
            }
            McpApprovalAnswer::Once | McpApprovalAnswer::Deny => false,
        };
        if allowed {
            approved();
        } else {
            let during_bypass = bypass.covers(who.program().as_ref(), &kind_of(who)).is_some();
            let paused = self.read_access.deny(who, during_bypass);
            note("denied", 0);
            if paused {
                Log::warn("read approval: 3 questions in a row were denied or not answered, no new ones for 10 minutes");
                self.audit(s, "read-access paused 10 min", 0, "");
                self.d.agent.notify_privacy(Self::PAUSED_TITLE, Self::PAUSED_BODY);
            }
        }
        self.read_access.stop_waiting(who);
    }

    pub(super) fn keep_check(&self) -> KeepCheck {
        match (self.password_is_set(), self.hello_works()) {
            (true, hello) if self.uses_password() || !hello => KeepCheck::Password,
            (_, true) => KeepCheck::Hello,
            _ => KeepCheck::No,
        }
    }

    // PRIVACY: a wrong password allows nothing and is asked again in the password step; the password store sets the waiting time between tries.
    pub(super) fn ask_user(
        &self,
        s: &ClientSession,
        req: &McpApprovalRequest,
        abandoned: &dyn Fn() -> bool,
        ct: &CancelToken,
    ) -> (McpApprovalAnswer, bool) {
        let mut req = req.clone();
        loop {
            let McpApprovalReply { answer, password } = self.d.agent.mcp_approve(&req, abandoned);
            if answer != McpApprovalAnswer::Always || !req.answers().contains(&answer) || abandoned() {
                return (answer, false);
            }
            let typed = password.is_some();
            let sure = self.confirm_lasting(s, req.keep, password, ct);
            if sure || !typed || req.keep != KeepCheck::Password || ct.is_cancelled() || abandoned() {
                return (answer, sure);
            }
            req.pass_wait = Some(self.d.password.as_ref().map_or(0, |p| p.retry_after_seconds()));
        }
    }

    pub(super) fn confirm_lasting(
        &self,
        s: &ClientSession,
        keep: KeepCheck,
        password: Option<Zeroizing<String>>,
        ct: &CancelToken,
    ) -> bool {
        let (how, ok) = match keep {
            KeepCheck::No => return false,
            KeepCheck::Hello => {
                let res = self.d.agent.verify_user_message(Self::ALWAYS_HELLO_MESSAGE, ct);
                ("hello", res.is_verified())
            }
            KeepCheck::Password => {
                let right = self.d.password.as_ref().zip(password).is_some_and(|(pw, typed)| {
                    !typed.is_empty() && pw.verify(Some(typed.as_str())) == PasswordCheck::Ok
                });
                ("password", right)
            }
        };
        self.audit(s, &format!("always allow {how}"), i32::from(ok), "");
        ok && !ct.is_cancelled()
    }

    fn keep_reader(&self, s: &ClientSession, info: &McpClientInfo) -> bool {
        let Some(key) = info.key.clone() else {
            return false;
        };
        let mut list = self.settings().ipc.read_clients;
        list.retain(|c| c.key != key);
        list.push(ReadClient { key, name: name_of(info) });
        self.save_readers(s, json!({ "readClients": list })).is_ok()
    }

    fn save_readers(&self, s: &ClientSession, ipc: serde_json::Value) -> Result<(), String> {
        self.save_settings_part(s, json!({ "ipc": ipc }))
    }

    fn save_settings_part(&self, s: &ClientSession, root: serde_json::Value) -> Result<(), String> {
        let (current, merged) = self.d.settings.preview_update(&root)?;
        let weakened = br_contracts::weakened_keys(&current, &merged);
        if let Some(err) = self.d.settings.try_update(&root) {
            Log::warn_err("read approval not saved", &err);
            return Err(err);
        }
        self.after_settings_change(s, &current, &self.settings(), &weakened);
        Ok(())
    }

    pub(super) fn read_access_verb(&self, s: &ClientSession, rest: &str) -> Reply {
        if let Some(locked) = self.lock_error(PipeKind::Ui) {
            return Reply::err(locked);
        }
        let (sub, what) = split_verb(rest.trim());
        let (sub, what) = (sub.to_ascii_lowercase(), what.trim());
        let ipc = self.settings().ipc;
        let without = |list: &[ReadClient], key: &str| -> Vec<ReadClient> {
            list.iter().filter(|c| c.key != key).cloned().collect()
        };
        let known = |list: &[ReadClient]| list.iter().find(|c| c.key == what).cloned();
        let gone = || Reply::err("That program is not in the list any more.");
        let saved = match (sub.as_str(), what.is_empty()) {
            ("", true) => return self.read_access_reply(),
            // PRIVACY: ending the pause only lets the questions open again.
            ("resume", true) => {
                self.read_access.resume();
                Ok(())
            }
            ("end", false) => {
                if !self.read_access.end(what) {
                    return gone();
                }
                Ok(())
            }
            ("remove", false) => {
                if known(&ipc.read_clients).is_none() {
                    return gone();
                }
                self.read_access.forget(what);
                self.save_readers(s, json!({ "readClients": without(&ipc.read_clients, what) }))
            }
            ("allow", false) => {
                let Some(who) = self.read_access.subject_of(what) else {
                    return gone();
                };
                if !who.lasting() {
                    return Reply::err(Self::ERR_NOT_LASTING);
                }
                if let Some(err) = self.identity_error("ipc.readClients") {
                    return Reply::err(&err);
                }
                if !self.keep_reader(s, &who.info) {
                    return Reply::err(Self::ERR_INTERNAL);
                }
                if let Some(id) = &who.id {
                    self.read_access.forget(id);
                }
                self.read_access.resume();
                Ok(())
            }
            ("block", false) => {
                let listed = known(&ipc.read_clients)
                    .map(|c| (ProgramId { id: c.key, lasting: true, rule: false }, c.name));
                let from_question = || {
                    let who = self.read_access.subject_of(what)?;
                    Some((who.program()?, name_of(&who.info)))
                };
                let Some((who, name)) = listed.or_else(from_question) else {
                    return gone();
                };
                self.block_program(s, &who, &name)
            }
            ("unblock", false) => {
                let now = self.d.settings.bypass().blocked_now().iter().any(|b| b.id == what);
                if !now && known(&ipc.read_blocked).is_none() {
                    return gone();
                }
                if !self.fresh_presence() {
                    return Reply::err(&Self::err_presence_required(&["ipc.readBlocked"]));
                }
                if now {
                    self.d.settings.bypass().unblock_now(what);
                    Ok(())
                } else {
                    self.save_readers(s, json!({ "readBlocked": without(&ipc.read_blocked, what) }))
                }
            }
            _ => return Reply::err(Self::USAGE_READ_ACCESS),
        };
        if let Err(e) = saved {
            return Reply::err(&e);
        }
        self.audit(s, &format!("read-access {sub}"), 1, "");
        self.read_access_reply()
    }

    // PRIVACY: a block ends every approval of the program, lasting ones too, and wins over a bypass. It needs no check; taking it back does.
    fn block_program(&self, s: &ClientSession, who: &ProgramId, name: &str) -> Result<(), String> {
        let bypass = self.d.settings.bypass();
        bypass.end_program(who);
        self.gate_callers.forget(who);
        if let Some(rule) = who.rule_name() {
            self.read_access.forget(&who.id);
            let off = GateCall::Enable { rule: rule.to_string(), on: false, presence_ok: false };
            return self.d.agent.gate(off).map(|_| ()).map_err(|e| e.to_string());
        }
        bypass.block_now(who, name);
        self.read_access.forget(&who.id);
        if !who.lasting {
            return Ok(());
        }
        let _ = self.mcp_gate.remove(&who.id);
        let st = self.settings();
        let others = |list: &[ReadClient]| -> Vec<ReadClient> {
            list.iter().filter(|c| c.key != who.id).cloned().collect()
        };
        let mut blocked = others(&st.ipc.read_blocked);
        blocked.push(ReadClient { key: who.id.clone(), name: name.to_string() });
        let pinned: Vec<&String> = st.gate.outside_clients.iter().filter(|k| **k != who.id).collect();
        self.save_settings_part(
            s,
            json!({
                "ipc": { "readClients": others(&st.ipc.read_clients), "readBlocked": blocked },
                "gate": { "outsideClients": pinned },
            }),
        )?;
        let now = bypass.blocked_now();
        now.iter().filter(|b| b.is(who)).for_each(|b| {
            bypass.unblock_now(&b.id);
        });
        self.d.agent.on_warnings_changed();
        Ok(())
    }

    pub(super) fn is_blocked(&self, who: Option<&ProgramId>) -> bool {
        self.d.settings.bypass().is_blocked_now(who)
            || who.is_some_and(|w| self.settings().ipc.read_blocked.iter().any(|c| c.key == w.id))
    }

    // PRIVACY: the answer to "asked 5 times in a minute". Allowing covers only that program and what it asked for, for 5 minutes, after a real check of the user.
    pub(super) fn program_ask_verb(&self, s: &ClientSession, rest: &str) -> Reply {
        if let Some(locked) = self.lock_error(PipeKind::Ui) {
            return Reply::err(locked);
        }
        let (id, answer) = split_verb(rest.trim());
        let bypass = self.d.settings.bypass();
        let epoch = bypass.epoch();
        let Some((mut ask, who)) = bypass.program_ask(id) else {
            return Reply::err("This question is over.");
        };
        let done = match answer.trim().to_ascii_lowercase().as_str() {
            "" => {
                ask.can_allow = self.can_check_identity();
                return Reply::ok(CoreJson::to_string(&ask).unwrap());
            }
            "allow" => {
                if let Some(err) = self.identity_error("security.bypass") {
                    return Reply::err(&err);
                }
                if self.is_blocked(Some(&who))
                    || !bypass.allow_program(id, epoch, &BypassToken::identity_checked())
                {
                    return Reply::err("This question is over.");
                }
                self.audit(s, &format!("bypass on program {} min ({}: {})", ask.minutes, ask.name, ask.kinds.join(",")), 1, "");
                Ok(())
            }
            "block" => {
                let name = if ask.display.is_empty() { &ask.name } else { &ask.display };
                let res = self.block_program(s, &who, name);
                self.audit(s, &format!("program blocked ({})", ask.name), i32::from(res.is_ok()), "");
                res
            }
            _ => return Reply::err(Self::USAGE_PROGRAM_ASK),
        };
        self.d.agent.on_warnings_changed();
        done.map_or_else(|e| Reply::err(&e), |()| Reply::ok("null".to_string()))
    }

    fn read_access_reply(&self) -> Reply {
        Reply::ok(CoreJson::to_string(&self.read_access.state(&self.settings(), self.d.settings.bypass().blocked_now())).unwrap())
    }
}

fn name_of(info: &McpClientInfo) -> String {
    let name: String = br_contracts::mcp_prompt::plain_name(&info.display).chars().take(400).collect();
    if name.trim().is_empty() { "?".to_string() } else { name }
}
