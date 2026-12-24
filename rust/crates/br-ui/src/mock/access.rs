// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Mock data for Bypass permissions, the question about one program and the programs that may read the history.

use br_contracts::bypass::{BypassActive, BypassFeature, BypassTerm, BypassTerms, PROGRAM_MINUTES, ProgramAsk, ProgramBypass};
use br_contracts::settings::ReadClient;
use chrono::{DateTime, Duration, Utc};

use super::AgentError;
use super::types::*;

const GONE: &str = "That program is not in the list any more.";
const OVER: &str = "This question is over.";

pub struct MockAccess {
    pub terms: BypassTerms,
    pub programs: Vec<ProgramBypass>,
    pub asks: Vec<ProgramAsk>,
    pub reads: ReadAccessState,
    pub mcp_temporary: Vec<McpTemporaryApproval>,
}

fn row(id: &str, name: &str, minutes_left: i64, mcp: bool, can_block: bool) -> ReadAccessRow {
    ReadAccessRow { id: id.into(), name: name.into(), minutes_left, mcp, can_block, can_allow: can_block && !mcp, held: false }
}

fn client(key: &str, name: &str) -> ReadClient {
    ReadClient { key: key.into(), name: name.into() }
}

fn ask(id: &str, name: &str, kinds: &[&str], what: &[&str], rule: bool) -> ProgramAsk {
    ProgramAsk {
        id: id.into(),
        name: name.into(),
        display: if rule { String::new() } else { format!("{name} (C:\\Tools\\{name}, not signed)") },
        count: 5,
        minutes: PROGRAM_MINUTES,
        kinds: kinds.iter().map(|k| k.to_string()).collect(),
        what: what.iter().map(|w| w.to_string()).collect(),
        rule,
        can_allow: true,
    }
}

impl MockAccess {
    pub fn new(filled: bool, on: bool, now: DateTime<Utc>) -> Self {
        let mut this = Self {
            terms: BypassTerms::default(),
            programs: Vec::new(),
            asks: Vec::new(),
            reads: ReadAccessState::default(),
            mcp_temporary: Vec::new(),
        };
        if filled {
            this.asks = vec![
                ask("a1", "claude.exe", &["mcpText", "mcpImages"], &["read your history", "get screenshots from your history"], false),
                ask("a2", "Send errors to chat", &["screenshots"], &["send screenshots to chat.example.com"], true),
            ];
            this.reads = ReadAccessState {
                allowed: vec![client("sha256:mock-backup", "backup-notes.exe"), client("signer:mock|Everything.exe", "Everything.exe")],
                blocked: vec![client("sha256:mock-scraper", "scraper.exe")],
                blocked_now: vec![BlockedProcess { id: "b1".into(), name: "python.exe".into() }],
                temporary: vec![row("r1", "Windows PowerShell, through the BetterRecall command line", 12, false, true), row("r2", "claude.exe", 4, true, true)],
                denied: vec![row("r3", "clipper.exe", 7, false, true), row("r4", "python.exe, unknown script", 9, false, false), ReadAccessRow { held: true, ..row("r6", "sync.exe", 6, false, true) }],
                waiting: vec![row("r5", "notepad++.exe", 0, false, true)],
                paused_minutes: 6,
                held_more: 2,
            };
            this.mcp_temporary = vec![McpTemporaryApproval {
                id: "m1".into(),
                client: "signer:Anthropic, PBC|claude.exe".into(),
                display: r"Claude (C:\Users\demo\AppData\Local\AnthropicClaude\claude.exe, signed by Anthropic, PBC)".into(),
                tool: "get_screenshot".into(),
                minutes_left: 9,
            }];
        }
        if on {
            this.turn_on(&[BypassFeature::Programs, BypassFeature::Mcp], 60, now);
            this.turn_on(&[BypassFeature::Ai], 0, now);
            this.programs = vec![ProgramBypass {
                id: "p1".into(),
                name: "claude.exe".into(),
                display: r"claude.exe (C:\Program Files\Claude\claude.exe, signed by Example Corp)".into(),
                kinds: vec!["mcpImages".into()],
                what: vec!["get screenshots from your history".into()],
                until: now + Duration::minutes(4),
            }];
        }
        this
    }

    pub fn active(&self, now: DateTime<Utc>) -> Vec<BypassActive> {
        self.terms
            .iter()
            .filter(|(_, t)| t.active_at(now))
            .map(|(f, t)| BypassActive { feature: f.id().to_string(), from: t.from, until: t.until })
            .collect()
    }

    pub fn programs(&self, now: DateTime<Utc>) -> Vec<ProgramBypass> {
        self.programs.iter().filter(|p| p.until > now).cloned().collect()
    }

    pub fn turn_on(&mut self, features: &[BypassFeature], minutes: i64, now: DateTime<Utc>) {
        if let Some(term) = BypassTerm::starting(now, minutes) {
            for f in features {
                self.terms.set(*f, term);
            }
        }
    }

    pub fn turn_off(&mut self, features: &[BypassFeature]) {
        if features.is_empty() {
            self.terms = BypassTerms::default();
            self.programs.clear();
        }
        for f in features {
            self.terms.remove(*f);
        }
    }

    pub fn ask(&self, id: &str) -> Result<ProgramAsk, AgentError> {
        self.asks.iter().find(|a| a.id == id).cloned().ok_or_else(|| AgentError::server(OVER))
    }

    pub fn answer(&mut self, id: &str, allow: bool, now: DateTime<Utc>) -> Result<(), AgentError> {
        let ask = self.ask(id)?;
        self.asks.retain(|a| a.id != id);
        if allow {
            self.programs.push(ProgramBypass {
                id: format!("p-{id}"),
                name: ask.name,
                display: ask.display,
                kinds: ask.kinds,
                what: ask.what,
                until: now + Duration::minutes(ask.minutes),
            });
        } else if !ask.rule {
            self.reads.blocked.push(client(&format!("sha256:mock-{id}"), &ask.name));
        }
        Ok(())
    }

    pub fn resume(&mut self) {
        self.reads.paused_minutes = 0;
        self.reads.held_more = 0;
        self.reads.denied.retain(|d| !d.held);
    }

    pub fn change(&mut self, change: ReadAccessChange, id: &str) -> Result<ReadAccessState, AgentError> {
        let r = &mut self.reads;
        let row = r.temporary.iter().chain(&r.denied).chain(&r.waiting).find(|x| x.id == id).map(|x| client(&format!("sha256:mock-{id}"), &x.name));
        let listed = r.allowed.iter().find(|c| c.key == id).cloned();
        let blocked = r.blocked.iter().any(|c| c.key == id) || r.blocked_now.iter().any(|b| b.id == id);
        let known = match change {
            ReadAccessChange::Unblock => blocked,
            _ => row.is_some() || listed.is_some(),
        };
        if !known {
            return Err(AgentError::server(GONE));
        }
        if change == ReadAccessChange::Allow || change == ReadAccessChange::End && r.denied.iter().any(|x| x.id == id) {
            self.resume();
        }
        let r = &mut self.reads;
        r.waiting.retain(|x| x.id != id);
        r.temporary.retain(|x| x.id != id);
        r.denied.retain(|x| x.id != id);
        match change {
            ReadAccessChange::Allow => r.allowed.extend(row),
            ReadAccessChange::Block => {
                r.allowed.retain(|c| c.key != id);
                r.blocked.extend(row.or(listed));
            }
            ReadAccessChange::Remove => r.allowed.retain(|c| c.key != id),
            ReadAccessChange::Unblock => {
                r.blocked.retain(|c| c.key != id);
                r.blocked_now.retain(|b| b.id != id);
            }
            ReadAccessChange::End => {}
        }
        Ok(r.clone())
    }
}
