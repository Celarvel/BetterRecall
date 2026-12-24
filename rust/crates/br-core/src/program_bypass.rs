// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Five approvals in a minute for one program (0.8.0): the suggestion, the bypass for only that program, and blocks of a running process.

use std::collections::HashMap;

use br_contracts::bypass::{BypassFeature, PROGRAM_MINUTES, ProgramAsk, ProgramBypass};
use br_contracts::mcp_prompt::plain_name;
use br_contracts::mcp_tools::mcp_tool;
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;

use crate::ipc::gate_callers::OutsideCaller;
use crate::ipc::mcp_gate::McpClientInfo;

const WINDOW_MS: i64 = 60_000;
const APPROVALS: usize = 5;
const GAP_MS: i64 = 30 * 60_000;
const ASK_MS: i64 = 30 * 60_000;
const ASKS_MAX: usize = 16;
const BLOCKED_MAX: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AskKind {
    ReadHistory,
    RecallGate,
    McpText,
    McpImages,
    McpTool(String),
    SendScreenshots(String),
}

impl AskKind {
    pub fn id(&self) -> String {
        match self {
            Self::ReadHistory => "read".to_string(),
            Self::RecallGate => "gate".to_string(),
            Self::McpText => "mcpText".to_string(),
            Self::McpImages => "mcpImages".to_string(),
            Self::McpTool(name) => format!("mcpTool:{name}"),
            Self::SendScreenshots(_) => "screenshots".to_string(),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::ReadHistory | Self::McpText => "read your history".to_string(),
            Self::RecallGate => "use Recall Gate".to_string(),
            Self::McpImages => "get screenshots from your history".to_string(),
            Self::McpTool(name) => mcp_tool(name).map_or_else(|| name.clone(), |t| t.action.to_string()),
            Self::SendScreenshots(to) => format!("send screenshots to {to}"),
        }
    }

    pub fn feature(&self) -> BypassFeature {
        match self {
            Self::ReadHistory | Self::RecallGate => BypassFeature::Programs,
            Self::McpText | Self::McpTool(_) => BypassFeature::Mcp,
            Self::McpImages => BypassFeature::McpImages,
            Self::SendScreenshots(_) => BypassFeature::Gate,
        }
    }

    fn mcp(&self) -> bool {
        matches!(self, Self::McpText | Self::McpTool(_) | Self::McpImages)
    }
}

// PRIVACY: the checked identity of the asking program: its key, or without one the running process, or a Recall Gate rule. Never a name it gives itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramId {
    pub id: String,
    pub lasting: bool,
    pub rule: bool,
}

impl ProgramId {
    pub fn of(info: &McpClientInfo, process: Option<String>) -> Option<Self> {
        let lasting = info.key.is_some();
        info.key.clone().or(process).map(|id| Self { id, lasting, rule: false })
    }

    pub fn caller(who: &OutsideCaller) -> Option<Self> {
        Self::of(&who.info, who.process.clone())
    }

    pub fn rule(name: &str) -> Self {
        Self { id: format!("rule:{name}"), lasting: true, rule: true }
    }

    pub fn rule_name(&self) -> Option<&str> {
        self.id.strip_prefix("rule:").filter(|_| self.rule)
    }
}

struct Approved {
    at: i64,
    who: ProgramId,
    kind: AskKind,
}

struct Ask {
    n: u64,
    who: ProgramId,
    name: String,
    display: String,
    kinds: Vec<AskKind>,
    until: i64,
}

struct Live {
    n: u64,
    who: ProgramId,
    name: String,
    display: String,
    kinds: Vec<AskKind>,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
    deadline: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockedNow {
    pub id: String,
    pub name: String,
    #[serde(skip)]
    who: String,
}

impl BlockedNow {
    pub(crate) fn is(&self, who: &ProgramId) -> bool {
        self.who == who.id
    }
}

#[derive(Default)]
pub(crate) struct Programs {
    next: u64,
    approved: Vec<Approved>,
    asked_at: HashMap<String, i64>,
    asks: Vec<Ask>,
    new_asks: Vec<ProgramAsk>,
    live: Vec<Live>,
    ended: Vec<String>,
    blocked: Vec<BlockedNow>,
}

const SHOWN_CHARS: usize = 400;

fn clean(name: &str) -> String {
    let name: String = plain_name(name).chars().take(SHOWN_CHARS).collect();
    if name.trim().is_empty() { "?".to_string() } else { name }
}

fn words(kinds: &[AskKind]) -> (Vec<String>, Vec<String>) {
    (kinds.iter().map(AskKind::id).collect(), kinds.iter().map(AskKind::label).collect())
}

impl Programs {
    pub(crate) fn end_overdue(&mut self, now: DateTime<Utc>, ticks: i64) {
        let ended = &mut self.ended;
        self.live.retain(|l| {
            let on = l.from <= now && now < l.until && ticks < l.deadline;
            if !on {
                ended.push(l.name.clone());
            }
            on
        });
        self.asks.retain(|a| ticks < a.until);
        self.approved.retain(|a| ticks.saturating_sub(a.at) < WINDOW_MS);
        self.asked_at.retain(|_, t| ticks.saturating_sub(*t) < GAP_MS);
    }

    pub(crate) fn on(&self, who: &str, kind: &AskKind) -> bool {
        self.live.iter().any(|l| l.who.id == who && l.kinds.contains(kind))
    }

    // PRIVACY: only prompts that the user allowed get here, each once, and each program is counted alone, so no program can force the suggestion or lend its approvals to another.
    pub(crate) fn note_approved(&mut self, who: &ProgramId, name: &str, kind: AskKind, ticks: i64) {
        self.approved.push(Approved { at: ticks, who: who.clone(), kind });
        let mine: Vec<&Approved> = self.approved.iter().filter(|a| a.who.id == who.id).collect();
        if mine.len() < APPROVALS || self.asked_at.contains_key(&who.id) || self.asks.len() >= ASKS_MAX {
            return;
        }
        let mut kinds: Vec<AskKind> = mine.iter().map(|a| a.kind.clone()).collect();
        kinds.sort();
        kinds.dedup();
        self.approved.retain(|a| a.who.id != who.id);
        self.asked_at.insert(who.id.clone(), ticks);
        self.next += 1;
        let short = if who.rule { name } else { name.split(" (").next().unwrap_or(name) };
        let display = if short == name { String::new() } else { clean(name) };
        let ask = Ask { n: self.next, who: who.clone(), name: clean(short), display, kinds, until: ticks + ASK_MS };
        self.new_asks.push(ask.view());
        self.asks.push(ask);
    }

    pub(crate) fn take_new_asks(&mut self) -> Vec<ProgramAsk> {
        std::mem::take(&mut self.new_asks)
    }

    pub(crate) fn take_ended(&mut self) -> Vec<String> {
        std::mem::take(&mut self.ended)
    }

    fn find(&self, id: &str) -> Option<&Ask> {
        self.asks.iter().find(|a| a.wire_id() == id)
    }

    pub(crate) fn ask(&self, id: &str) -> Option<(ProgramAsk, ProgramId)> {
        self.find(id).map(|a| (a.view(), a.who.clone()))
    }

    pub(crate) fn allow(&mut self, id: &str, now: DateTime<Utc>, ticks: i64) -> bool {
        let Some(at) = self.asks.iter().position(|a| a.wire_id() == id) else {
            return false;
        };
        let ask = self.asks.remove(at);
        if self.is_blocked(&ask.who.id) {
            return false;
        }
        let time = Duration::minutes(PROGRAM_MINUTES);
        self.live.retain(|l| l.who.id != ask.who.id);
        self.live.push(Live {
            n: ask.n,
            who: ask.who,
            name: ask.name,
            display: ask.display,
            kinds: ask.kinds,
            from: now,
            until: now + time,
            deadline: ticks + time.num_milliseconds(),
        });
        true
    }

    pub(crate) fn rows(&self) -> Vec<ProgramBypass> {
        self.live
            .iter()
            .map(|l| {
                let (kinds, what) = words(&l.kinds);
                ProgramBypass { id: format!("p{}", l.n), name: l.name.clone(), display: l.display.clone(), kinds, what, until: l.until }
            })
            .collect()
    }

    pub(crate) fn end(&mut self, id: &str) -> bool {
        let before = self.live.len();
        self.live.retain(|l| format!("p{}", l.n) != id);
        self.live.len() < before
    }

    pub(crate) fn end_program(&mut self, who: &str) {
        self.live.retain(|l| l.who.id != who);
        self.asks.retain(|a| a.who.id != who);
        self.new_asks.retain(|a| self.asks.iter().any(|b| b.wire_id() == a.id));
        self.approved.retain(|a| a.who.id != who);
    }

    // PRIVACY: turning MCP or the pipe off ends what a bypass allowed through it.
    pub(crate) fn end_way_in(&mut self, mcp: bool) {
        for l in &mut self.live {
            l.kinds.retain(|k| matches!(k, AskKind::SendScreenshots(_)) || k.mcp() != mcp);
        }
        self.live.retain(|l| !l.kinds.is_empty());
    }

    pub(crate) fn end_all(&mut self) {
        self.live.clear();
        self.asks.clear();
        self.new_asks.clear();
        self.approved.clear();
    }

    pub(crate) fn block(&mut self, who: &str, name: &str) {
        self.end_program(who);
        if self.is_blocked(who) {
            return;
        }
        if self.blocked.len() >= BLOCKED_MAX {
            self.blocked.remove(0);
        }
        self.next += 1;
        self.blocked.push(BlockedNow { id: format!("b{}", self.next), name: clean(name), who: who.to_string() });
    }

    pub(crate) fn is_blocked(&self, who: &str) -> bool {
        self.blocked.iter().any(|b| b.who == who)
    }

    pub(crate) fn blocked(&self) -> Vec<BlockedNow> {
        self.blocked.clone()
    }

    pub(crate) fn unblock(&mut self, id: &str) -> bool {
        let before = self.blocked.len();
        self.blocked.retain(|b| b.id != id);
        self.blocked.len() < before
    }
}

impl Ask {
    fn wire_id(&self) -> String {
        format!("s{}", self.n)
    }

    fn view(&self) -> ProgramAsk {
        let (kinds, what) = words(&self.kinds);
        ProgramAsk {
            id: self.wire_id(),
            name: self.name.clone(),
            display: self.display.clone(),
            count: APPROVALS,
            minutes: PROGRAM_MINUTES,
            kinds,
            what,
            rule: self.who.rule,
            can_allow: false,
        }
    }
}
