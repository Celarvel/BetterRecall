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
pub const PENDING_PER_IMAGE: usize = 3;
pub const TOAST_GAP: Duration = Duration::from_secs(30);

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
    #[serde(skip)]
    pub image: String,
    #[serde(skip)]
    pub process: Option<(i32, u64)>,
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
    once: Mutex<HashMap<(i32, u64), Instant>>,
    recent: Mutex<VecDeque<OutsideCall>>,
    next_id: Mutex<u64>,
    toast: Mutex<(Option<Instant>, u32)>,
}

impl GateCallers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check(
        &self,
        info: &McpClientInfo,
        image: &str,
        process: Option<(i32, u64)>,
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
        // PRIVACY: Allow once is bound to the asking process (pid + creation time), never to a display string.
        if let Some(proc_key) = process {
            let mut once = self.once.lock().unwrap_or_else(|e| e.into_inner());
            once.retain(|_, t| now.duration_since(*t) < ONCE_TTL);
            if once.remove(&proc_key).is_some() {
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
        // PRIVACY: a flood of new callers never pushes out a prompt the user may be answering.
        let same_image = pending
            .iter()
            .filter(|p| p.image.eq_ignore_ascii_case(image))
            .count();
        if pending.len() >= PENDING_MAX || same_image >= PENDING_PER_IMAGE {
            return (CallerVerdict::Prompted, None);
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
            image: image.to_string(),
            process,
        };
        pending.push(p.clone());
        (CallerVerdict::Prompted, Some(p))
    }

    pub fn toast_allowed(&self) -> Option<u32> {
        let now = Instant::now();
        let mut t = self.toast.lock().unwrap_or_else(|e| e.into_inner());
        if t.0.is_some_and(|last| now.duration_since(last) < TOAST_GAP) {
            t.1 = t.1.saturating_add(1);
            return None;
        }
        let skipped = t.1;
        *t = (Some(now), 0);
        Some(skipped)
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
        if answer == CallerAnswer::AllowOnce && p.process.is_none() {
            return None;
        }
        pending.remove(idx);
        drop(pending);
        Some(match answer {
            CallerAnswer::Allow => AnswerEffect::Pin(p.key.unwrap_or_default()),
            CallerAnswer::Never => AnswerEffect::Block(p.key.unwrap_or_default()),
            CallerAnswer::AllowOnce => {
                if let Some(k) = p.process {
                    self.once
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(k, Instant::now());
                }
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

pub fn signer_label(info: &McpClientInfo) -> String {
    match info.key.as_deref() {
        Some(k) if k.starts_with("signer:") => {
            let signer = k["signer:".len()..].split('|').next().unwrap_or("");
            format!("signed by {signer}")
        }
        Some(k) if k.starts_with("sha256:") => "not signed".to_string(),
        Some(_) => "script".to_string(),
        None => match info.check {
            McpClientCheck::ScriptHost => "script".to_string(),
            McpClientCheck::Unsigned => "not signed".to_string(),
            _ => "unknown signer".to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller(key: &str) -> McpClientInfo {
        McpClientInfo {
            key: Some(key.to_string()),
            display: key.to_string(),
            claim: None,
            check: McpClientCheck::ScriptHost,
        }
    }

    #[test]
    fn caller_flood_keeps_first_prompt() {
        let _why = br_testwhy::why!("s17 verified 2026-12-21: a flood of new callers from one host no longer evicts an earlier Allow prompt, and toasts are spaced 30 s apart");
        let g = GateCallers::new();
        let (_, first) = g.check(&caller("real"), r"C:\real.exe", None, &[], &[]);
        let first = first.expect("first caller gets a prompt");
        for i in 0..40 {
            let _ = g.check(&caller(&format!("flood{i}")), r"C:\py\python.exe", None, &[], &[]);
        }
        let pending = g.pending();
        assert!(pending.iter().any(|p| p.id == first.id));
        assert_eq!(1 + PENDING_PER_IMAGE, pending.len());
        assert_eq!(Some(0), g.toast_allowed());
        assert_eq!(None, g.toast_allowed());
    }
}
