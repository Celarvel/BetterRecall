// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate outside callers (plan 0.7.0 s17): pinned allow-list check, pending Allow prompts,
//! one-shot grants and the last 20 outside calls.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::ipc::mcp_gate::{McpClientCheck, McpClientInfo};

pub const ONCE_TTL: Duration = Duration::from_secs(120);
pub const PROMPT_TTL: Duration = Duration::from_secs(600);
pub const RECENT_MAX: usize = 20;
pub const PENDING_MAX: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerVerdict {
    Allowed,
    Prompted,
    Blocked,
    Unidentified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerAnswer {
    Allow,
    AllowOnce,
    Deny,
    Never,
}

impl CallerAnswer {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "allow" => Some(Self::Allow),
            "once" => Some(Self::AllowOnce),
            "deny" => Some(Self::Deny),
            "never" => Some(Self::Never),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingCaller {
    pub id: String,
    pub display: String,
    pub script_host: bool,
    pub can_pin: bool,
    #[serde(skip)]
    pub key: Option<String>,
    #[serde(skip)]
    pub since: Option<Instant>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutsideCall {
    pub ts: String,
    pub caller: String,
    pub verb: String,
    pub result: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerEffect {
    None,
    Pin(String),
    Block(String),
}

#[derive(Default)]
pub struct GateCallers {
    pending: Mutex<Vec<PendingCaller>>,
    once: Mutex<HashMap<String, Instant>>,
    recent: Mutex<VecDeque<OutsideCall>>,
    next_id: Mutex<u64>,
}

impl GateCallers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check(
        &self,
        info: &McpClientInfo,
        pinned: &[String],
        blocked: &[String],
    ) -> (CallerVerdict, Option<PendingCaller>) {
        let now = Instant::now();
        if let Some(key) = info.key.as_deref() {
            if blocked.iter().any(|k| k == key) {
                return (CallerVerdict::Blocked, None);
            }
            if pinned.iter().any(|k| k == key) {
                return (CallerVerdict::Allowed, None);
            }
        }
        let once_key = info.key.clone().unwrap_or_else(|| format!("display:{}", info.display));
        {
            let mut once = self.once.lock().unwrap_or_else(|e| e.into_inner());
            once.retain(|_, t| now.duration_since(*t) < ONCE_TTL);
            if once.remove(&once_key).is_some() {
                return (CallerVerdict::Allowed, None);
            }
        }
        if info.check == McpClientCheck::Unknown || info.check == McpClientCheck::RelayCopy {
            return (CallerVerdict::Unidentified, None);
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|p| p.since.is_some_and(|t| now.duration_since(t) < PROMPT_TTL));
        if pending
            .iter()
            .any(|p| p.key == info.key && p.display == info.display)
        {
            return (CallerVerdict::Prompted, None);
        }
        if pending.len() >= PENDING_MAX {
            pending.remove(0);
        }
        let mut n = self.next_id.lock().unwrap_or_else(|e| e.into_inner());
        *n += 1;
        let p = PendingCaller {
            id: format!("c{}", *n),
            display: info.display.clone(),
            script_host: info.check == McpClientCheck::ScriptHost,
            can_pin: info.key.is_some(),
            key: info.key.clone(),
            since: Some(now),
        };
        pending.push(p.clone());
        (CallerVerdict::Prompted, Some(p))
    }

    pub fn pending(&self) -> Vec<PendingCaller> {
        let now = Instant::now();
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|p| p.since.is_some_and(|t| now.duration_since(t) < PROMPT_TTL));
        pending.clone()
    }

    pub fn answer(&self, id: &str, answer: CallerAnswer) -> Option<AnswerEffect> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let idx = pending.iter().position(|p| p.id == id)?;
        let p = pending[idx].clone();
        if matches!(answer, CallerAnswer::Allow | CallerAnswer::Never) && p.key.is_none() {
            return None;
        }
        pending.remove(idx);
        drop(pending);
        Some(match answer {
            CallerAnswer::Allow => AnswerEffect::Pin(p.key.unwrap_or_default()),
            CallerAnswer::Never => AnswerEffect::Block(p.key.unwrap_or_default()),
            CallerAnswer::AllowOnce => {
                let k = p.key.unwrap_or_else(|| format!("display:{}", p.display));
                self.once
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(k, Instant::now());
                AnswerEffect::None
            }
            CallerAnswer::Deny => AnswerEffect::None,
        })
    }

    pub fn record(&self, call: OutsideCall) {
        let mut r = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        if r.len() >= RECENT_MAX {
            r.pop_front();
        }
        r.push_back(call);
    }

    pub fn recent(&self) -> Vec<OutsideCall> {
        self.recent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn clear(&self) {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.once.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}
