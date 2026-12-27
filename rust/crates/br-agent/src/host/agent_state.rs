// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Read gate and pause controller (`AgentState.cs`).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};

use crate::native::tick_count64;

type WallClock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;
type MonoClock = Arc<dyn Fn() -> i64 + Send + Sync>;

struct GateState {
    until: Option<DateTime<Utc>>,
    until_mono: i64,
    user_locked: bool,
    ui_open: bool,
    ui_until_mono: i64,
    ui_in_front: bool,
    ui_opened_mono: i64,
    ui_holds: u32,
    ui_background_pending: bool,
    locks: u64,
}

pub const UNLOCK_GRACE_MS: i64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiRelock {
    pub foreground_min: i32,
    pub background_min: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiPresence {
    Foreground,
    Background,
    Activity,
}

impl UiPresence {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "foreground" => Some(Self::Foreground),
            "background" => Some(Self::Background),
            "activity" => Some(Self::Activity),
            _ => None,
        }
    }
}

pub struct ReadGate {
    now: WallClock,
    mono_ms: MonoClock,
    state: Mutex<GateState>,
}

impl Default for ReadGate {
    fn default() -> Self {
        Self::new()
    }
}

impl ReadGate {
    pub fn new() -> Self {
        Self::with_clocks(Arc::new(Utc::now), Arc::new(tick_count64))
    }

    pub fn with_clock(now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        let wall: WallClock = Arc::new(now);
        let wall2 = wall.clone();
        Self::with_clocks(wall, Arc::new(move || wall2().timestamp_millis()))
    }

    pub fn with_clocks(now: WallClock, mono_ms: MonoClock) -> Self {
        Self {
            now,
            mono_ms,
            state: Mutex::new(GateState {
                until: None,
                until_mono: 0,
                user_locked: false,
                ui_open: false,
                ui_until_mono: 0,
                ui_opened_mono: 0,
                ui_holds: 0,
                ui_background_pending: false,
                ui_in_front: false,
                locks: 0,
            }),
        }
    }

    // PRIVACY: Expiry checks use mono_ms so setting the wall clock back cannot extend an unlock.
    fn ui_live(&self, st: &GateState) -> bool {
        st.ui_open && !st.user_locked && (st.ui_holds > 0 || (self.mono_ms)() < st.ui_until_mono)
    }

    // PRIVACY: Explicit user_locked (lock hotkey or panic) fails closed even when require_unlock is false.
    pub fn is_ui_open(&self, require_unlock: bool) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.user_locked {
            return false;
        }
        !require_unlock || self.ui_live(&st)
    }

    pub fn presence(&self, p: UiPresence, relock: UiRelock) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let live = self.ui_live(&st);
        let now = (self.mono_ms)();
        match p {
            UiPresence::Foreground | UiPresence::Activity => {
                st.ui_in_front = true;
                st.ui_background_pending = false;
                if live {
                    st.ui_until_mono = now + minutes_ms(relock.foreground_min.max(1));
                }
            }
            UiPresence::Background => {
                st.ui_in_front = false;
                if live && st.ui_holds > 0 {
                    st.ui_background_pending = true;
                } else if live {
                    st.ui_until_mono = now + minutes_ms(relock.background_min.max(0));
                    if relock.background_min <= 0 {
                        let grace_end = st.ui_opened_mono + UNLOCK_GRACE_MS;
                        if now < grace_end {
                            st.ui_until_mono = grace_end;
                        } else {
                            st.ui_open = false;
                        }
                    }
                }
            }
        }
    }

    pub fn is_user_locked(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).user_locked
    }

    pub fn hold_ui(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ui_holds += 1;
    }

    pub fn release_ui(&self, relock: UiRelock) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ui_holds = st.ui_holds.saturating_sub(1);
        if st.ui_holds > 0 {
            return false;
        }
        let now = (self.mono_ms)();
        let background = std::mem::take(&mut st.ui_background_pending) && !st.ui_in_front;
        if !background {
            if st.ui_open && !st.user_locked && now >= st.ui_until_mono {
                st.ui_until_mono = now + minutes_ms(relock.foreground_min.max(1));
            }
            return false;
        }
        if !st.ui_open || st.user_locked {
            return false;
        }
        st.ui_until_mono = now + minutes_ms(relock.background_min.max(0));
        if relock.background_min <= 0 {
            st.ui_open = false;
            return true;
        }
        false
    }

    // PRIVACY: Pipe read gate also fails closed on user_locked and enforces expiry via mono_ms.
    pub fn is_open(&self, require_unlock: bool) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.user_locked {
            return false;
        }
        if !require_unlock {
            return true;
        }
        st.until.is_some() && (self.mono_ms)() < st.until_mono
    }

    // LOCK: rules count BetterRecall as unlocked while the window or the scripts are; user Lock closes both.
    pub fn is_open_for_rules(&self, require_unlock: bool) -> bool {
        self.is_open(require_unlock) || self.is_ui_open(require_unlock)
    }

    pub fn until(&self) -> Option<DateTime<Utc>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.user_locked
            && let Some(u) = st.until
            && (self.mono_ms)() < st.until_mono
        {
            Some(u)
        } else {
            None
        }
    }

    pub fn lock_by_user(&self) {
        self.lock_numbered();
    }

    pub fn lock_numbered(&self) -> u64 {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.until = None;
        st.ui_open = false;
        st.user_locked = true;
        st.locks += 1;
        st.locks
    }

    pub fn release_user_lock(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.user_locked = false;
    }

    pub fn locks(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).locks
    }

    // PRIVACY: a check that began before a lock must not open what was locked meanwhile.
    pub fn open_since(&self, locks: u64, timeout_min: i32, relock: UiRelock) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.locks != locks {
            return false;
        }
        self.open_held(&mut st, timeout_min, relock);
        true
    }

    pub fn open(&self, timeout_min: i32, relock: UiRelock) -> DateTime<Utc> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.open_held(&mut st, timeout_min, relock)
    }

    fn open_held(&self, st: &mut GateState, timeout_min: i32, relock: UiRelock) -> DateTime<Utc> {
        let span = Duration::minutes(timeout_min.max(1) as i64);
        let now = (self.mono_ms)();
        st.user_locked = false;
        st.until_mono = now + span.num_milliseconds();
        st.ui_open = true;
        st.ui_in_front = true;
        st.ui_until_mono = now + minutes_ms(relock.foreground_min.max(1));
        st.ui_opened_mono = now;
        let u = (self.now)() + span;
        st.until = Some(u);
        u
    }

    pub fn close(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.until = None;
        st.ui_open = false;
        st.locks += 1;
    }
}

fn minutes_ms(min: i32) -> i64 {
    i64::from(min) * 60_000
}

pub type ChangedCallback = Arc<dyn Fn() + Send + Sync>;
pub type ExpiredCallback = Arc<dyn Fn(&str) + Send + Sync>;

struct PauseState {
    reasons: HashMap<String, Option<DateTime<Utc>>>,
    deadlines: HashMap<String, i64>,
    expired: Vec<String>,
}

pub struct PauseHold<'a> {
    ctl: &'a PauseController,
    reason: &'static str,
}

impl Drop for PauseHold<'_> {
    fn drop(&mut self) {
        self.ctl.clear(self.reason);
    }
}

pub struct PauseController {
    now: WallClock,
    mono_ms: MonoClock,
    // LOCK: Never hold state, changed_listeners, or expired_listeners across listener callbacks.
    state: Mutex<PauseState>,
    changed_listeners: Mutex<Vec<ChangedCallback>>,
    expired_listeners: Mutex<Vec<ExpiredCallback>>,
}

impl Default for PauseController {
    fn default() -> Self {
        Self::new()
    }
}

impl PauseController {
    // PRIVACY: Higher-priority privacy and key-lock reasons always surface above user or power pauses.
    const PRIORITY: &'static [&'static str] = &[
        "consent",
        "keylocked",
        "keylost",
        "storeerror",
        br_contracts::PAUSE_HISTORY_NEWER,
        "lock",
        "panic",
        "storage",
        "user",
        "bench",
        "ipc",
        "mcp",
        "fullscreen",
        "battery",
    ];

    pub fn new() -> Self {
        Self::with_clocks(Arc::new(Utc::now), Arc::new(tick_count64))
    }

    pub fn with_clock(now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        let wall: WallClock = Arc::new(now);
        let wall2 = wall.clone();
        Self::with_clocks(wall, Arc::new(move || wall2().timestamp_millis()))
    }

    pub fn with_clocks(now: WallClock, mono_ms: MonoClock) -> Self {
        Self {
            now,
            mono_ms,
            state: Mutex::new(PauseState {
                reasons: HashMap::new(),
                deadlines: HashMap::new(),
                expired: Vec::new(),
            }),
            changed_listeners: Mutex::new(Vec::new()),
            expired_listeners: Mutex::new(Vec::new()),
        }
    }

    pub fn on_changed(&self, cb: impl Fn() + Send + Sync + 'static) {
        self.changed_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::new(cb));
    }

    pub fn on_expired(&self, cb: impl Fn(&str) + Send + Sync + 'static) {
        self.expired_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::new(cb));
    }

    pub fn set(&self, reason: &str, until: Option<DateTime<Utc>>) {
        let changed = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&old) = st.reasons.get(reason)
                && old == until
            {
                return;
            }
            st.reasons.insert(reason.to_string(), until);
            if let Some(u) = until {
                let delta_ms = (u - (self.now)()).num_milliseconds().max(0);
                st.deadlines
                    .insert(reason.to_string(), (self.mono_ms)() + delta_ms);
            } else {
                st.deadlines.remove(reason);
            }
            true
        };
        if changed {
            self.raise_changed();
        }
    }

    pub fn hold(&self, reason: &'static str) -> PauseHold<'_> {
        self.set(reason, None);
        PauseHold { ctl: self, reason }
    }

    pub fn clear(&self, reason: &str) {
        let removed = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.deadlines.remove(reason);
            st.reasons.remove(reason).is_some()
        };
        if removed {
            self.raise_changed();
        }
    }

    pub fn holds(&self, reasons: &[&str]) -> BTreeMap<String, Option<DateTime<Utc>>> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.expire_locked(&mut st);
        reasons
            .iter()
            .filter_map(|r| st.reasons.get(*r).map(|u| (r.to_string(), *u)))
            .collect()
    }

    pub fn has(&self, reason: &str) -> bool {
        let (expired, has) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let expired = self.expire_locked(&mut st);
            (expired, st.reasons.contains_key(reason))
        };
        self.raise_expired();
        if expired {
            self.raise_changed();
        }
        has
    }

    pub const REQUEST_REASONS: [&'static str; 3] = ["user", "ipc", "mcp"];

    pub fn paused_by_request(&self) -> bool {
        Self::REQUEST_REASONS.iter().any(|r| self.has(r))
    }

    pub fn keyframes_paused(&self) -> bool {
        self.current().0.is_some()
    }

    pub fn continuous_paused(&self, during_fullscreen: bool) -> bool {
        let (expired, paused) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let expired = self.expire_locked(&mut st);
            let paused = st.reasons.keys().any(|r| {
                if r == "fullscreen" && during_fullscreen {
                    return false;
                }
                !matches!(r.as_str(), "battery" | "storage")
            });
            (expired, paused)
        };
        self.raise_expired();
        if expired {
            self.raise_changed();
        }
        paused
    }

    pub fn transcripts_paused(&self) -> bool {
        self.continuous_paused(true) || self.has("storage")
    }

    pub fn current(&self) -> (Option<String>, Option<DateTime<Utc>>) {
        let (expired, result) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let expired = self.expire_locked(&mut st);
            let mut res: (Option<String>, Option<DateTime<Utc>>) = (None, None);
            for &p in Self::PRIORITY {
                if let Some(&until) = st.reasons.get(p) {
                    res = (Some(p.to_string()), until);
                    break;
                }
            }
            if res.0.is_none()
                && let Some((k, &v)) = st.reasons.iter().next()
            {
                res = (Some(k.clone()), v);
            }
            (expired, res)
        };
        self.raise_expired();
        if expired {
            self.raise_changed();
        }
        result
    }

    fn expire_locked(&self, st: &mut PauseState) -> bool {
        if st.deadlines.is_empty() {
            return false;
        }
        let t = (self.mono_ms)();
        let gone: Vec<String> = st
            .deadlines
            .iter()
            .filter_map(|(k, &v)| if t >= v { Some(k.clone()) } else { None })
            .collect();
        for g in &gone {
            st.reasons.remove(g);
            st.deadlines.remove(g);
        }
        let any = !gone.is_empty();
        st.expired.extend(gone);
        any
    }

    // LOCK: Clone and release changed_listeners before invoking callbacks so listeners can re-enter PauseController.
    fn raise_changed(&self) {
        let listeners = self
            .changed_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for cb in listeners {
            cb();
        }
    }

    // LOCK: Drain expired under state, drop state, then clone and drop expired_listeners before invoking callbacks.
    fn raise_expired(&self) {
        let list: Vec<String> = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.expired.is_empty() {
                return;
            }
            std::mem::take(&mut st.expired)
        };
        let listeners = self
            .expired_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for r in &list {
            for cb in &listeners {
                cb(r);
            }
        }
    }
}
