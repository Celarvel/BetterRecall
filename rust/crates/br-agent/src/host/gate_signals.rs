// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.7.0 s19: Recall Gate signals from processed data (transcripts, blocked and dropped frames,
//! model verdicts, on-screen entity kinds). Producers push only kinds a loaded rule wants; the gate
//! host drains the queue on its tick. Text is redacted before it gets here.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

pub const WANT_TRANSCRIPT: u32 = 1;
pub const WANT_BLOCKED: u32 = 2;
pub const WANT_DROPPED: u32 = 4;
pub const WANT_MODEL: u32 = 8;
pub const WANT_ENTITY: u32 = 16;

pub const MAX_QUEUE: usize = 256;
pub const MAX_ENTITY_FRAMES: usize = 64;
pub const REPEAT_QUIET_MS: i64 = 5_000;

pub const BLOCKED_REASONS: &[&str] =
    &["no_ocr", "nsfw", "explicit_text", "deny_list", "capture_excluded", "private_browser", "unscanned_hold"];
pub const DROPPED_REASONS: &[&str] = &["duplicate", "behind_queue", "encode_budget"];
pub const TRANSCRIPT_SOURCES: &[&str] = &["mic", "system", "any"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signal {
    Transcript { ts: i64, source: &'static str, text: String },
    Blocked { ts: i64, app: String, reason: &'static str },
    Dropped { ts: i64, reason: &'static str },
    ModelFlagged { ts: i64, kind: String },
}

impl Signal {
    fn want_bit(&self) -> u32 {
        match self {
            Signal::Transcript { .. } => WANT_TRANSCRIPT,
            Signal::Blocked { .. } => WANT_BLOCKED,
            Signal::Dropped { .. } => WANT_DROPPED,
            Signal::ModelFlagged { .. } => WANT_MODEL,
        }
    }

    fn repeat_key(&self) -> Option<String> {
        match self {
            Signal::Blocked { app, reason, .. } => Some(format!("b\t{reason}\t{app}")),
            Signal::Dropped { reason, .. } => Some(format!("d\t{reason}")),
            Signal::ModelFlagged { kind, .. } => Some(format!("m\t{kind}")),
            _ => None,
        }
    }

    fn ts(&self) -> i64 {
        match self {
            Signal::Transcript { ts, .. }
            | Signal::Blocked { ts, .. }
            | Signal::Dropped { ts, .. }
            | Signal::ModelFlagged { ts, .. } => *ts,
        }
    }
}

#[derive(Default)]
struct State {
    queue: VecDeque<Signal>,
    last_seen: HashMap<String, i64>,
    entities: VecDeque<((i64, i32), Vec<String>)>,
}

static WANTED: AtomicU32 = AtomicU32::new(0);
static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

pub fn set_wanted(mask: u32) {
    let prev = WANTED.swap(mask, Ordering::AcqRel);
    if prev != mask {
        with(|s| {
            s.queue.retain(|sig| mask & sig.want_bit() != 0);
            if mask & WANT_ENTITY == 0 {
                s.entities.clear();
            }
            if mask & (WANT_BLOCKED | WANT_DROPPED) == 0 {
                s.last_seen.clear();
            }
        });
    }
}

pub fn clear() {
    with(|s| {
        s.queue.clear();
        s.entities.clear();
        s.last_seen.clear();
    });
}

pub fn wants(bit: u32) -> bool {
    WANTED.load(Ordering::Acquire) & bit != 0
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn push(sig: Signal) {
    if !wants(sig.want_bit()) {
        return;
    }
    with(|s| {
        if let Some(key) = sig.repeat_key() {
            let ts = sig.ts();
            if s.last_seen.get(&key).is_some_and(|last| ts - *last < REPEAT_QUIET_MS && ts >= *last) {
                return;
            }
            if s.last_seen.len() >= MAX_QUEUE {
                s.last_seen.clear();
            }
            s.last_seen.insert(key, ts);
        }
        if s.queue.len() >= MAX_QUEUE {
            s.queue.pop_front();
        }
        s.queue.push_back(sig);
    });
}

pub fn blocked(app: &str, reason: &'static str) {
    if wants(WANT_BLOCKED) {
        push(Signal::Blocked { ts: now_ms(), app: app.to_string(), reason });
    }
}

pub fn dropped(reason: &'static str) {
    if wants(WANT_DROPPED) {
        push(Signal::Dropped { ts: now_ms(), reason });
    }
}

pub fn transcript(ts: i64, source: &str, text: &str) {
    if !wants(WANT_TRANSCRIPT) || text.is_empty() {
        return;
    }
    let source = if source == "mic" { "mic" } else { "system" };
    push(Signal::Transcript { ts, source, text: text.to_string() });
}

pub fn drain() -> Vec<Signal> {
    with(|s| s.queue.drain(..).collect())
}

pub fn nsfw_flagged() {
    let ts = now_ms();
    if wants(WANT_BLOCKED) {
        push(Signal::Blocked { ts, app: String::new(), reason: "nsfw" });
    }
    if wants(WANT_MODEL) {
        push(Signal::ModelFlagged { ts, kind: "nsfw".to_string() });
    }
}

pub fn entity_kind(label: &str) -> String {
    let l = label.to_ascii_lowercase();
    match l.as_str() {
        "birthdate" | "birth_date" | "dob" => "birth_date".to_string(),
        "location" => "address".to_string(),
        _ => l,
    }
}

pub fn note_entities(ts_ms: i64, monitor: i32, labels: impl IntoIterator<Item = String>) {
    if !wants(WANT_ENTITY) {
        return;
    }
    let mut kinds: Vec<String> = labels.into_iter().map(|l| entity_kind(&l)).collect();
    kinds.sort();
    kinds.dedup();
    with(|s| {
        if s.entities.len() >= MAX_ENTITY_FRAMES {
            s.entities.pop_front();
        }
        s.entities.push_back(((ts_ms, monitor), kinds));
    });
}

pub fn take_entities(ts_ms: i64, monitor: i32) -> Vec<String> {
    with(|s| {
        let pos = s.entities.iter().position(|(k, _)| *k == (ts_ms, monitor));
        pos.and_then(|i| s.entities.remove(i)).map(|(_, v)| v).unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_follow_wanted_mask_and_quiet_repeats() {
        let _why = br_testwhy::why!("s19 verified 2026-12-21: gate signals are kept only for kinds a rule wants, the same blocked reason+app is quiet for 5 s, entity kinds are matched by frame time+monitor, repeated nsfw ModelFlagged is quiet for 5 s");
        set_wanted(0);
        drain();
        dropped("duplicate");
        assert!(drain().is_empty());
        set_wanted(WANT_BLOCKED | WANT_ENTITY | WANT_MODEL);
        push(Signal::Blocked { ts: 1_000, app: "a".to_string(), reason: "nsfw" });
        push(Signal::Blocked { ts: 2_000, app: "a".to_string(), reason: "nsfw" });
        push(Signal::Blocked { ts: 2_000, app: "b".to_string(), reason: "nsfw" });
        push(Signal::Blocked { ts: 7_000, app: "a".to_string(), reason: "nsfw" });
        push(Signal::Dropped { ts: 7_000, reason: "duplicate" });
        assert_eq!(drain().len(), 3);
        note_entities(5, 1, vec!["EMAIL".to_string(), "location".to_string(), "email".to_string()]);
        assert_eq!(take_entities(5, 2), Vec::<String>::new());
        assert_eq!(take_entities(5, 1), vec!["address".to_string(), "email".to_string()]);
        push(Signal::ModelFlagged { ts: 9, kind: "nsfw".to_string() });
        push(Signal::ModelFlagged { ts: 900, kind: "nsfw".to_string() });
        assert_eq!(drain(), vec![Signal::ModelFlagged { ts: 9, kind: "nsfw".to_string() }]);
        set_wanted(0);
    }
}
