// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Which other programs may read the history (0.8.0): approvals for 15 minutes, answers and open questions in memory.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use br_contracts::{ReadClient, Settings};
use serde::Serialize;

use crate::ipc::mcp_gate::{McpClientInfo, TEMPORARY_MS, minutes_left};
use crate::ipc::process_info::ProcessInfo;
use crate::program_bypass::{BlockedNow, ProgramId};
use crate::win32::tick_count64;

const DENIED_MS: i64 = 10 * 60_000;
const SEEN_MS: i64 = 60_000;
const SEEN_MAX: usize = 64;
const WAITING_MAX: usize = 16;
const WAITING_PER_IMAGE: usize = 3;
const DENIED_MAX: usize = 256;

pub const ERR_PENDING: &str = "approval_pending";
pub const ERR_DENIED: &str = "approval_denied";
pub const ERR_BLOCKED: &str = "approval_blocked";
pub const TEXT_PENDING: &str =
    "BetterRecall asked you whether this program may read your history. Answer there, then try again.";
pub const TEXT_DENIED: &str = "You did not allow this program to read your history. BetterRecall asks again after 10 minutes at the earliest.";
pub const TEXT_BLOCKED: &str = "This program is not allowed to read your history.";
pub const TEXT_UNKNOWN: &str = "BetterRecall could not identify this program.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadSubject {
    pub info: McpClientInfo,
    pub id: Option<String>,
    pub image: String,
    pub via_cli: bool,
    pub mcp: bool,
}

impl ReadSubject {
    pub fn new(
        info: McpClientInfo,
        process: Option<String>,
        image: &str,
        via_cli: bool,
        mcp: bool,
    ) -> Self {
        // PRIVACY: a program without a key is known only by its running process, so its approval ends with it.
        let id = info.key.clone().or(process);
        Self { info, id, image: image.to_string(), via_cli, mcp }
    }

    pub fn program(&self) -> Option<ProgramId> {
        ProgramId::of(&self.info, self.id.clone())
    }

    pub fn name(&self) -> String {
        self.info.display.chars().filter(|c| !c.is_control()).take(200).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadVerdict {
    Allowed,
    Bypassed,
    Blocked,
    Denied,
    Unknown,
    Waiting,
    Ask,
}

struct Temporary {
    id: u64,
    subject: ReadSubject,
    until: i64,
}

struct Denied {
    id: u64,
    subject: ReadSubject,
    until: i64,
    during_bypass: bool,
}

#[derive(Default)]
struct State {
    next: u64,
    temporary: Vec<Temporary>,
    denied: Vec<Denied>,
    waiting: Vec<ReadSubject>,
    seen: HashMap<(i32, u64), (ReadSubject, i64)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadRow {
    pub id: String,
    pub name: String,
    pub minutes_left: i64,
    pub mcp: bool,
    pub can_block: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadAccessState {
    pub allowed: Vec<ReadClient>,
    pub blocked: Vec<ReadClient>,
    pub blocked_now: Vec<BlockedNow>,
    pub temporary: Vec<ReadRow>,
    pub denied: Vec<ReadRow>,
    pub waiting: Vec<String>,
}

#[derive(Default)]
pub struct ReadAccess {
    st: Mutex<State>,
}

fn same(a: &ReadSubject, b: &ReadSubject) -> bool {
    a.mcp == b.mcp && a.id.is_some() && a.id == b.id
}

impl ReadAccess {
    fn lock(&self) -> MutexGuard<'_, State> {
        let now = tick_count64();
        let mut st = self.st.lock().unwrap_or_else(|e| e.into_inner());
        st.temporary.retain(|t| now < t.until);
        st.denied.retain(|d| now < d.until);
        st
    }

    // PRIVACY: a block and an earlier "Don't allow" count before a bypass; one that is newer than the answer replaces it.
    pub fn verdict(&self, who: &ReadSubject, s: &Settings, bypass: bool) -> ReadVerdict {
        let listed = |list: &[ReadClient]| {
            who.info.key.as_ref().is_some_and(|k| list.iter().any(|c| c.key == *k))
        };
        if listed(&s.ipc.read_blocked) {
            return ReadVerdict::Blocked;
        }
        // PRIVACY: a program that the user put on the allowed list was chosen by its path; an empty list allows nobody to read.
        let chosen = !who.mcp
            && !who.image.is_empty()
            && s.ipc.allow_clients.iter().any(|a| ProcessInfo::same_path(Some(&who.image), Some(a)));
        if chosen || listed(&s.ipc.read_clients) {
            return ReadVerdict::Allowed;
        }
        let st = self.lock();
        if st.temporary.iter().any(|t| same(&t.subject, who)) {
            ReadVerdict::Allowed
        } else if st.waiting.iter().any(|w| same(w, who)) {
            ReadVerdict::Waiting
        } else if st.denied.iter().any(|d| same(&d.subject, who) && (d.during_bypass || !bypass)) {
            ReadVerdict::Denied
        } else if bypass {
            ReadVerdict::Bypassed
        } else if who.id.is_none() {
            ReadVerdict::Unknown
        } else {
            ReadVerdict::Ask
        }
    }

    pub fn known_process(&self, pid: i32, created: u64) -> Option<ReadSubject> {
        let now = tick_count64();
        let st = self.lock();
        st.seen.get(&(pid, created)).filter(|(_, at)| now - at < SEEN_MS).map(|(s, _)| s.clone())
    }

    pub fn remember_process(&self, pid: i32, created: u64, who: &ReadSubject) {
        let now = tick_count64();
        let mut st = self.lock();
        st.seen.retain(|_, (_, at)| now - *at < SEEN_MS);
        if st.seen.len() >= SEEN_MAX {
            st.seen.clear();
        }
        st.seen.insert((pid, created), (who.clone(), now));
    }

    // PRIVACY: a flood of new programs cannot queue windows without end or push out one the user is answering.
    pub fn start_waiting(&self, who: &ReadSubject) -> bool {
        let mut st = self.lock();
        let same_image = st.waiting.iter().filter(|w| w.image.eq_ignore_ascii_case(&who.image)).count();
        if st.waiting.iter().any(|w| same(w, who))
            || st.waiting.len() >= WAITING_MAX
            || same_image >= WAITING_PER_IMAGE
        {
            return false;
        }
        st.waiting.push(who.clone());
        true
    }

    pub fn stop_waiting(&self, who: &ReadSubject) {
        self.lock().waiting.retain(|w| !same(w, who));
    }

    pub fn allow_for_now(&self, who: &ReadSubject) {
        let mut st = self.lock();
        st.next += 1;
        let id = st.next;
        st.temporary.retain(|t| !same(&t.subject, who));
        st.denied.retain(|d| !same(&d.subject, who));
        st.temporary.push(Temporary { id, subject: who.clone(), until: tick_count64() + TEMPORARY_MS });
    }

    pub fn deny(&self, who: &ReadSubject, during_bypass: bool) {
        let mut st = self.lock();
        st.next += 1;
        let id = st.next;
        st.denied.retain(|d| !same(&d.subject, who));
        if st.denied.len() >= DENIED_MAX {
            st.denied.remove(0);
        }
        st.denied.push(Denied {
            id,
            subject: who.clone(),
            until: tick_count64() + DENIED_MS,
            during_bypass,
        });
    }

    pub fn end(&self, id: &str) -> bool {
        let mut st = self.lock();
        let before = st.temporary.len() + st.denied.len();
        st.temporary.retain(|t| format!("r{}", t.id) != id);
        st.denied.retain(|d| format!("r{}", d.id) != id);
        st.temporary.len() + st.denied.len() < before
    }

    pub fn subject_of(&self, id: &str) -> Option<ReadSubject> {
        let st = self.lock();
        let temporary = st.temporary.iter().map(|t| (t.id, &t.subject));
        let denied = st.denied.iter().map(|d| (d.id, &d.subject));
        temporary.chain(denied).find(|(n, _)| format!("r{n}") == id).map(|(_, s)| s.clone())
    }

    pub fn forget(&self, who: &str) {
        let mut st = self.lock();
        let other = |s: &ReadSubject| s.id.as_deref() != Some(who);
        st.temporary.retain(|t| other(&t.subject));
        st.denied.retain(|d| other(&d.subject));
    }

    pub fn clear_temporary(&self) {
        self.lock().temporary.clear();
    }

    pub fn clear_for(&self, mcp: bool) {
        let mut st = self.lock();
        st.temporary.retain(|t| t.subject.mcp != mcp);
        st.denied.retain(|d| d.subject.mcp != mcp);
    }

    pub fn state(&self, s: &Settings, blocked_now: Vec<BlockedNow>) -> ReadAccessState {
        let now = tick_count64();
        let st = self.lock();
        let row = |id: u64, s: &ReadSubject, until: i64| ReadRow {
            id: format!("r{id}"),
            name: s.name(),
            minutes_left: minutes_left(until, now),
            mcp: s.mcp,
            can_block: s.id.is_some(),
        };
        ReadAccessState {
            allowed: s.ipc.read_clients.clone(),
            blocked: s.ipc.read_blocked.clone(),
            blocked_now,
            temporary: st.temporary.iter().map(|t| row(t.id, &t.subject, t.until)).collect(),
            denied: st.denied.iter().map(|d| row(d.id, &d.subject, d.until)).collect(),
            waiting: st.waiting.iter().map(ReadSubject::name).collect(),
        }
    }
}
