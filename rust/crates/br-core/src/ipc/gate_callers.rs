// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate outside callers (plan 0.7.0 s17): pinned allow-list check, pending Allow prompts,
//! one-shot grants and the last 20 outside calls.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::ipc::mcp_gate::{McpClientCheck, McpClientInfo};
use crate::program_bypass::ProgramId;

pub const ONCE_TTL: Duration = Duration::from_secs(120);
pub const PROMPT_TTL: Duration = Duration::from_secs(600);
pub const RECENT_MAX: usize = 20;
pub const PENDING_MAX: usize = 16;
pub const PENDING_PER_IMAGE: usize = 3;
pub const TOAST_GAP: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutsideCaller {
    pub info: McpClientInfo,
    pub once_key: Option<String>,
    pub image: String,
    pub process: Option<String>,
    pub via_cli: bool,
}

impl OutsideCaller {
    pub fn unknown() -> Self {
        Self {
            info: McpClientInfo::unknown(),
            once_key: None,
            image: String::new(),
            process: None,
            via_cli: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerVerdict {
    Allowed,
    Bypassed,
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
    pub once_key: Option<String>,
    #[serde(skip)]
    pub who: Option<ProgramId>,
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
    once: Mutex<HashMap<(String, String), Instant>>,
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
        once_key: Option<&str>,
        pinned: &[String],
        blocked: &[String],
        bypass: bool,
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
        // PRIVACY: Allow once is bound to the caller key plus the program file, never to a display string.
        if let Some(k) = once_key {
            let mut once = self.once.lock().unwrap_or_else(|e| e.into_inner());
            once.retain(|_, t| now.duration_since(*t) < ONCE_TTL);
            if once.remove(&once_id(k, image)).is_some() {
                return (CallerVerdict::Allowed, None);
            }
        }
        if info.check == McpClientCheck::Unknown || info.check == McpClientCheck::RelayCopy {
            return (CallerVerdict::Unidentified, None);
        }
        if bypass {
            return (CallerVerdict::Bypassed, None);
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|p| p.since.is_some_and(|t| now.duration_since(t) < PROMPT_TTL));
        if pending.iter().any(|p| {
            p.key == info.key && p.once_key.as_deref() == once_key && p.display == info.display
        }) {
            return (CallerVerdict::Prompted, None);
        }
        // PRIVACY: an edited script replaces the question about its older version; the new question has a new id, so an answer to the old one allows nothing.
        if info.check == McpClientCheck::ScriptHost && info.key.is_some() {
            pending.retain(|p| {
                !(p.key.is_some() && p.display == info.display && p.image.eq_ignore_ascii_case(image))
            });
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
            display: br_contracts::mcp_prompt::plain_name(&info.display),
            script_host: info.check == McpClientCheck::ScriptHost,
            can_pin: info.key.is_some(),
            key: info.key.clone(),
            since: Some(now),
            image: image.to_string(),
            once_key: once_key.map(str::to_string),
            who: None,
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

    pub fn set_program(&self, id: &str, who: Option<ProgramId>) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = pending.iter_mut().find(|p| p.id == id) {
            p.who = who;
        }
    }

    // PRIVACY: a block also takes back an open question and an unused Allow once.
    pub fn forget(&self, who: &ProgramId) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut once = self.once.lock().unwrap_or_else(|e| e.into_inner());
        for p in pending.iter().filter(|p| p.who.as_ref() == Some(who)) {
            if let Some(k) = &p.once_key {
                once.remove(&once_id(k, &p.image));
            }
        }
        pending.retain(|p| p.who.as_ref() != Some(who));
        once.retain(|(k, _), _| *k != who.id);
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
        if answer == CallerAnswer::AllowOnce && p.once_key.is_none() {
            return None;
        }
        pending.remove(idx);
        drop(pending);
        Some(match answer {
            CallerAnswer::Allow => AnswerEffect::Pin(p.key.unwrap_or_default()),
            CallerAnswer::Never => AnswerEffect::Block(p.key.unwrap_or_default()),
            CallerAnswer::AllowOnce => {
                if let Some(k) = p.once_key {
                    self.once
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(once_id(&k, &p.image), Instant::now());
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

fn once_id(key: &str, image: &str) -> (String, String) {
    (key.to_string(), image.to_lowercase())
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
        let (_, first) = g.check(&caller("real"), r"C:\real.exe", None, &[], &[], false);
        let first = first.expect("first caller gets a prompt");
        for i in 0..40 {
            let _ = g.check(&caller(&format!("flood{i}")), r"C:\py\python.exe", None, &[], &[], false);
        }
        let pending = g.pending();
        assert!(pending.iter().any(|p| p.id == first.id));
        assert_eq!(1 + PENDING_PER_IMAGE, pending.len());
        assert_eq!(Some(0), g.toast_allowed());
        assert_eq!(None, g.toast_allowed());
    }

    #[test]
    fn an_edited_script_replaces_the_question_about_its_older_version() {
        let _why = br_testwhy::why!("r2-pin-script: a script refused twice in different versions stood twice in the waiting list with the same text; the newer question replaces the older one, and an answer to the old one allows nothing");
        const IMAGE: &str = r"C:\tools\powershell.exe";
        let g = GateCallers::new();
        let info = |key: &str| McpClientInfo { display: r"PowerShell running C:\x\a.ps1".into(), ..caller(key) };
        let ask = |key: &str| g.check(&info(key), IMAGE, Some(key), &[], &[], false).0;
        assert_eq!(CallerVerdict::Prompted, ask("script:one"));
        let old = g.pending()[0].id.clone();
        assert_eq!(CallerVerdict::Prompted, ask("script:two"));
        let now = g.pending();
        assert_eq!(1, now.len());
        assert_ne!(old, now[0].id);
        assert_eq!(None, g.answer(&old, CallerAnswer::AllowOnce));
        assert_eq!(CallerVerdict::Prompted, ask("script:one"));
    }

    #[test]
    fn allow_once_lets_the_next_run_of_the_same_program_through() {
        let _why = br_testwhy::why!("s20 B6: Allow once was tied to the process that asked, so curl, scripts and inline code were refused again on every new run; the grant is tied to the caller key plus the program file and lets one call through");
        const IMAGE: &str = r"C:\tools\python.exe";
        let ask = |g: &GateCallers, info: &McpClientInfo, image: &str, once: &str| {
            g.check(info, image, Some(once), &[], &[], false).0
        };
        let inline = McpClientInfo { key: None, ..caller("python running inline:ab") };
        for info in [caller("script:one"), inline] {
            let g = GateCallers::new();
            assert_eq!(CallerVerdict::Prompted, ask(&g, &info, IMAGE, "one"));
            assert_eq!(CallerVerdict::Prompted, ask(&g, &info, IMAGE, "one"));
            let pending = g.pending();
            assert_eq!(1, pending.len(), "asking again keeps one prompt");
            assert_eq!(Some(AnswerEffect::None), g.answer(&pending[0].id, CallerAnswer::AllowOnce));
            assert_eq!(CallerVerdict::Prompted, ask(&g, &info, IMAGE, "two"), "same text, other key");
            assert_eq!(CallerVerdict::Prompted, ask(&g, &info, r"C:\other\python.exe", "one"));
            assert_eq!(CallerVerdict::Allowed, ask(&g, &info, r"c:\Tools\Python.exe", "one"));
            assert_eq!(CallerVerdict::Prompted, ask(&g, &info, IMAGE, "one"), "only one call");
        }
    }
}
