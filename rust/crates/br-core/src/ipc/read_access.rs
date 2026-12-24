// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Which other programs may read the history (0.8.0): approvals for 15 minutes, answers and open questions in memory.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, MutexGuard};

use br_contracts::{ReadClient, Settings};
use serde::Serialize;

use crate::ipc::mcp_gate::{McpClientInfo, TEMPORARY_MS, minutes_left};
use crate::program_bypass::{BlockedNow, ProgramId};
use crate::win32::tick_count64;

const DENIED_MS: i64 = 10 * 60_000;
const SEEN_MS: i64 = 60_000;
const SEEN_MAX: usize = 64;
const WAITING_MAX: usize = 16;
const WAITING_PER_IMAGE: usize = 3;
const DENIED_MAX: usize = 256;
const HELD_MAX: usize = 32;
const HELD_COUNT_MAX: usize = 1000;
const PAUSE_AFTER: u32 = 3;
const PAUSE_MS: i64 = 10 * 60_000;

pub const ERR_PENDING: &str = "approval_pending";
pub const ERR_DENIED: &str = "approval_denied";
pub const ERR_BLOCKED: &str = "approval_blocked";
pub const TEXT_PENDING: &str =
    "BetterRecall asked you whether this program may read your history. Answer there, then try again.";
pub const TEXT_DENIED: &str = "You did not allow this program to read your history. BetterRecall asks again after 10 minutes at the earliest.";
pub const TEXT_PAUSED: &str = "BetterRecall is not asking about new programs right now, because several questions were denied or not answered. You can allow this program in BetterRecall, under Settings.";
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

    pub fn lasting(&self) -> bool {
        self.info.key.is_some()
    }

    // PRIVACY: without a lasting key every new process looks like a new program, so an answer also counts for its program file. AI clients have no file here; their description names it.
    fn same_file(&self, other: &Self) -> bool {
        let file = |s: &Self| if s.image.is_empty() { s.info.display.clone() } else { s.image.clone() };
        self.mcp == other.mcp
            && !self.lasting()
            && !other.lasting()
            && file(self).eq_ignore_ascii_case(&file(other))
    }

    pub fn name(&self) -> String {
        br_contracts::mcp_prompt::plain_name(&self.info.display).chars().take(400).collect()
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
    Paused,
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
    held: bool,
}

#[derive(Default)]
struct State {
    next: u64,
    refused_in_a_row: u32,
    last_refused: i64,
    held_more: HashSet<String>,
    paused_until: Option<i64>,
    temporary: Vec<Temporary>,
    denied: Vec<Denied>,
    waiting: Vec<(u64, ReadSubject)>,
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
    pub can_allow: bool,
    pub held: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadAccessState {
    pub allowed: Vec<ReadClient>,
    pub blocked: Vec<ReadClient>,
    pub blocked_now: Vec<BlockedNow>,
    pub temporary: Vec<ReadRow>,
    pub denied: Vec<ReadRow>,
    pub waiting: Vec<ReadRow>,
    pub paused_minutes: i64,
    pub held_more: usize,
}

#[derive(Default)]
pub struct ReadAccess {
    st: Mutex<State>,
    skipped_ms: AtomicI64,
}

fn same(a: &ReadSubject, b: &ReadSubject) -> bool {
    a.mcp == b.mcp && a.id.is_some() && a.id == b.id
}

impl State {
    fn denied_for(&self, who: &ReadSubject, bypass: bool) -> bool {
        self.denied.iter().any(|d| {
            !d.held && (same(&d.subject, who) || d.subject.same_file(who)) && (d.during_bypass || !bypass)
        })
    }

    fn add_denied(&mut self, who: &ReadSubject, until: i64, during_bypass: bool, held: bool) {
        self.next += 1;
        self.denied.retain(|d| !same(&d.subject, who) && !d.subject.same_file(who));
        if self.denied.len() >= DENIED_MAX {
            let oldest_held = self.denied.iter().position(|d| d.held).unwrap_or(0);
            self.denied.remove(oldest_held);
        }
        self.denied.push(Denied { id: self.next, subject: who.clone(), until, during_bypass, held });
    }

    fn resume(&mut self) {
        self.refused_in_a_row = 0;
        self.paused_until = None;
        self.held_more.clear();
        self.denied.retain(|d| !d.held);
    }
}

impl ReadAccess {
    fn now(&self) -> i64 {
        tick_count64() + self.skipped_ms.load(Ordering::Relaxed)
    }

    #[doc(hidden)]
    pub fn skip_time_for_test(&self, ms: i64) {
        self.skipped_ms.fetch_add(ms, Ordering::Relaxed);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        let now = self.now();
        let mut st = self.st.lock().unwrap_or_else(|e| e.into_inner());
        st.temporary.retain(|t| now < t.until);
        st.denied.retain(|d| now < d.until);
        if st.paused_until.is_some_and(|t| now >= t) {
            st.resume();
        }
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
        // PRIVACY: ipc.allowClients only lets a program connect; it names a path, which says nothing about the file there now.
        if listed(&s.ipc.read_clients) {
            return ReadVerdict::Allowed;
        }
        let st = self.lock();
        if st.temporary.iter().any(|t| same(&t.subject, who)) {
            ReadVerdict::Allowed
        } else if st.denied_for(who, bypass) {
            ReadVerdict::Denied
        } else if st.waiting.iter().any(|(_, w)| same(w, who)) {
            ReadVerdict::Waiting
        } else if bypass {
            ReadVerdict::Bypassed
        } else if who.id.is_none() {
            ReadVerdict::Unknown
        } else if st.paused_until.is_some() {
            ReadVerdict::Paused
        } else {
            ReadVerdict::Ask
        }
    }

    pub fn known_process(&self, pid: i32, created: u64) -> Option<ReadSubject> {
        let now = self.now();
        let st = self.lock();
        st.seen.get(&(pid, created)).filter(|(_, at)| now - at < SEEN_MS).map(|(s, _)| s.clone())
    }

    pub fn remember_process(&self, pid: i32, created: u64, who: &ReadSubject) {
        let now = self.now();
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
        let same_image = st.waiting.iter().filter(|(_, w)| w.image.eq_ignore_ascii_case(&who.image)).count();
        if st.waiting.iter().any(|(_, w)| same(w, who))
            || st.waiting.len() >= WAITING_MAX
            || same_image >= WAITING_PER_IMAGE
        {
            return false;
        }
        st.next += 1;
        let id = st.next;
        st.waiting.push((id, who.clone()));
        true
    }

    pub fn stop_waiting(&self, who: &ReadSubject) {
        self.lock().waiting.retain(|(_, w)| !same(w, who));
    }

    // PRIVACY: a program that was settled on the page is not waiting any more, so its open window closes and decides nothing.
    pub fn is_waiting(&self, who: &ReadSubject) -> bool {
        self.lock().waiting.iter().any(|(_, w)| same(w, who))
    }

    pub fn allow_for_now(&self, who: &ReadSubject) {
        let mut st = self.lock();
        st.next += 1;
        let id = st.next;
        st.temporary.retain(|t| !same(&t.subject, who));
        st.denied.retain(|d| !same(&d.subject, who));
        st.resume();
        st.temporary.push(Temporary { id, subject: who.clone(), until: self.now() + TEMPORARY_MS });
    }

    // PRIVACY: true when this was one refusal too many, so no program may open another window for a while.
    pub fn deny(&self, who: &ReadSubject, during_bypass: bool) -> bool {
        let now = self.now();
        let mut st = self.lock();
        st.add_denied(who, now + DENIED_MS, during_bypass, false);
        if st.paused_until.is_some() {
            return false;
        }
        if now - st.last_refused >= PAUSE_MS {
            st.refused_in_a_row = 0;
        }
        st.last_refused = now;
        st.refused_in_a_row += 1;
        if st.refused_in_a_row < PAUSE_AFTER {
            return false;
        }
        st.paused_until = Some(now + PAUSE_MS);
        true
    }

    pub fn paused(&self) -> bool {
        self.lock().paused_until.is_some()
    }

    // PRIVACY: what could not ask during the pause is shown on the page, so the user can still allow it there.
    pub fn hold(&self, who: &ReadSubject) {
        let mut st = self.lock();
        let Some(until) = st.paused_until else {
            return;
        };
        let known = st.denied.iter().any(|d| same(&d.subject, who) || d.subject.same_file(who));
        if known {
            return;
        }
        if st.denied.iter().filter(|d| d.held).count() < HELD_MAX {
            st.add_denied(who, until, false, true);
        } else if st.held_more.len() < HELD_COUNT_MAX {
            st.held_more.extend(who.id.clone());
        }
    }

    pub fn resume(&self) {
        self.lock().resume();
    }

    pub fn end(&self, id: &str) -> bool {
        let mut st = self.lock();
        // PRIVACY: taking back a "no" on the page is the user asking to be asked again.
        if st.denied.iter().any(|d| format!("r{}", d.id) == id) {
            st.denied.retain(|d| format!("r{}", d.id) != id);
            st.resume();
            return true;
        }
        let before = st.temporary.len();
        st.temporary.retain(|t| format!("r{}", t.id) != id);
        st.temporary.len() < before
    }

    pub fn subject_of(&self, id: &str) -> Option<ReadSubject> {
        let st = self.lock();
        let temporary = st.temporary.iter().map(|t| (t.id, &t.subject));
        let denied = st.denied.iter().map(|d| (d.id, &d.subject));
        let waiting = st.waiting.iter().map(|(id, s)| (*id, s));
        temporary.chain(denied).chain(waiting).find(|(n, _)| format!("r{n}") == id).map(|(_, s)| s.clone())
    }

    pub fn forget(&self, who: &str) {
        let mut st = self.lock();
        let other = |s: &ReadSubject| s.id.as_deref() != Some(who);
        st.temporary.retain(|t| other(&t.subject));
        st.waiting.retain(|(_, w)| other(w));
        // PRIVACY: the "no" to a program without a lasting key also holds for its other processes, which a block does not reach.
        st.denied.retain(|d| other(&d.subject) || !d.subject.lasting());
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
        let now = self.now();
        let st = self.lock();
        let row = |id: u64, s: &ReadSubject, until: i64, held: bool| ReadRow {
            id: format!("r{id}"),
            name: s.name(),
            minutes_left: minutes_left(until, now),
            mcp: s.mcp,
            can_block: s.id.is_some(),
            can_allow: s.lasting(),
            held,
        };
        ReadAccessState {
            allowed: s.ipc.read_clients.clone(),
            blocked: s.ipc.read_blocked.clone(),
            blocked_now,
            temporary: st.temporary.iter().map(|t| row(t.id, &t.subject, t.until, false)).collect(),
            denied: st.denied.iter().map(|d| row(d.id, &d.subject, d.until, d.held)).collect(),
            waiting: st.waiting.iter().map(|(id, w)| row(*id, w, now, false)).collect(),
            held_more: st.held_more.len(),
            paused_minutes: st.paused_until.map_or(0, |t| minutes_left(t, now)),
        }
    }
}
