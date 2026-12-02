// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Read gate and pause controller (`AgentState.cs`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};

use crate::native::tick_count64;

type WallClock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;
type MonoClock = Arc<dyn Fn() -> i64 + Send + Sync>;

struct GateState {
    until: Option<DateTime<Utc>>,
    until_mono: i64,
    user_locked: bool,
    /// 0.4.3: the UI side of the gate (see [`ReadGate::presence`]).
    ui_open: bool,
    ui_until_mono: i64,
    ui_in_front: bool,
    /// When the UI side last opened (monotonic ms), for [`UNLOCK_GRACE_MS`].
    ui_opened_mono: i64,
    /// Long UI requests running (sweep 12 Ac1); a background report waits for them.
    ui_holds: u32,
    ui_background_pending: bool,
}

/// Sweep 12: the unlock prompt (Windows Hello) takes the front, so br-ui reports "background"
/// during it and focus comes back only after the prompt closes. An instant background relock
/// waits this long after an unlock; coming back in front within it keeps the UI open.
pub const UNLOCK_GRACE_MS: i64 = 10_000;

/// How long the UI stays unlocked (0.4.3, `security.foregroundRelockMin` /
/// `security.backgroundRelockMin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiRelock {
    /// Idle minutes while a BetterRecall window is in front.
    pub foreground_min: i32,
    /// Minutes after no BetterRecall window is in front; 0 relocks at once.
    pub background_min: i32,
}

/// What br-ui reports about its windows (`presence` verb, 0.4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiPresence {
    /// A BetterRecall window came to the front.
    Foreground,
    /// No BetterRecall window is in front any more.
    Background,
    /// Mouse or key input in a BetterRecall window (sent at most every 30 s).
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

/// Windows Hello / password read gate, closed on lock or session lock. Two windows open at an
/// unlock (0.4.3): pipes (MCP, CLI) read for `security.unlockTimeoutMin`; the UI stays open while
/// it is in use in front (idle timer) and for a short time in the background, as br-ui reports.
/// Timeouts run on a monotonic clock (counts sleep, ignores wall-clock steps).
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
            }),
        }
    }

    fn ui_live(&self, st: &GateState) -> bool {
        // Sweep 13 N7: work the user started (an export, a chat answer) keeps the UI open past
        // the idle deadline while it runs; `release_ui` starts the idle time again.
        st.ui_open && !st.user_locked && (st.ui_holds > 0 || (self.mono_ms)() < st.ui_until_mono)
    }

    /// The UI side of the gate (Ui pipe, status `locked`).
    pub fn is_ui_open(&self, require_unlock: bool) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.user_locked {
            return false;
        }
        !require_unlock || self.ui_live(&st)
    }

    /// br-ui's windows came to the front, left it, or saw input. Moves only the UI deadline and
    /// never reopens a closed gate. Background with `background_min` 0 closes the UI side at once.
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
                    // An export or chat answer the user started is still running.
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

    /// Lock, Panic or session lock and no unlock since.
    pub fn is_user_locked(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).user_locked
    }

    /// A long UI request started (sweep 12 Ac1).
    pub fn hold_ui(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ui_holds += 1;
    }

    /// A long UI request ended. When it was the last one and the UI went to the background
    /// meanwhile, the background rule applies now. Returns true when the UI side closed.
    pub fn release_ui(&self, relock: UiRelock) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ui_holds = st.ui_holds.saturating_sub(1);
        if st.ui_holds > 0 {
            return false;
        }
        let now = (self.mono_ms)();
        let background = std::mem::take(&mut st.ui_background_pending) && !st.ui_in_front;
        if !background {
            // Sweep 13 N7: the idle deadline passed while the work ran; the idle time starts now.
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

    /// Pipes (MCP, CLI): open for `security.unlockTimeoutMin` after an unlock.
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

    /// User pressed Lock (button, hotkey, tray, lock verb): closed until the next unlock,
    /// whatever `security.requireUnlock` says (D4).
    pub fn lock_by_user(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.until = None;
        st.ui_open = false;
        st.user_locked = true;
    }

    /// Unlock with `security.requireUnlock` off: lift the user lock.
    pub fn release_user_lock(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.user_locked = false;
    }

    /// Unlock: opens the pipe window for `timeout_min` and the UI side on its foreground idle
    /// timer (an unlock is done in front; the Hello prompt may hold the front meanwhile, and br-ui
    /// reports where it really is right after).
    pub fn open(&self, timeout_min: i32, relock: UiRelock) -> DateTime<Utc> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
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

/// Capture pause reasons with priority ordering and monotonic deadlines (`PauseController`).
pub struct PauseController {
    now: WallClock,
    mono_ms: MonoClock,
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
    const PRIORITY: &'static [&'static str] = &[
        "consent",
        "keylocked",
        "keylost",
        "storeerror",
        "lock",
        "panic",
        "storage",
        "user",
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
