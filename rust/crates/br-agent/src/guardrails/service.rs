// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Background MTA guardrail scanner (`GuardrailService.cs`).

use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use br_contracts::Settings;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use crate::capture::output_capture::DirtyMapper;
use crate::guardrails::browser_badge::BrowserBadgeDetector;
use crate::guardrails::password_probe::PasswordFieldProbe;
use crate::guardrails::policy::{BadgeResult, GuardDecision, GuardReason, GuardrailPolicy, WindowInfo};
use crate::guardrails::shell_surfaces::ShellSurfaces;
use crate::guardrails::window_inspector::{
    GuardSnapshot, UnshownWindow, WindowInspector, WindowState, intersects,
};
use crate::native::{MASK_EVERYTHING, Rect, current_process_id, tick_count64};
use crate::util::AgentLog;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AudioGate {
    #[default]
    Allowed,
    Blocked,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AudioVerdict {
    pub gate: AudioGate,
    pub app: String,
    pub epoch: i64,
    pub hwnd: isize,
}

impl AudioVerdict {
    pub fn allowed() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FgEvent {
    pub epoch: i64,
    pub hwnd: isize,
    pub app: String,
    pub gate: AudioGate,
}

const FG_EVENTS_KEEP: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrabApproval {
    pub at_ms: i64,
    pub fg_epoch: i64,
    pub hwnd: isize,
    pub monitor: i32,
    pub bounds: Rect,
    pub mask_only: bool,
}

const SURFACES: isize = -1;

struct DeniedWindow {
    hwnd: isize,
    live: bool,
    main: bool,
    state: WindowState,
    seen: Vec<(Rect, i64)>,
}

#[derive(Default)]
pub struct DeniedTrail {
    windows: Vec<DeniedWindow>,
    allowed: HashSet<isize>,
    denied_tab: bool,
}

impl DeniedTrail {
    pub const KEEP_MS: i64 = 500;

    pub fn scanned(&mut self, denied: &[(isize, Rect)], now_ms: i64) {
        for w in &mut self.windows {
            if w.live
                && w.state == WindowState::Shown
                && !denied.iter().any(|&(h, _)| h == w.hwnd)
                && let Some(last) = w.seen.iter_mut().max_by_key(|(_, at)| *at)
            {
                last.1 = now_ms;
            }
            w.live = false;
        }
        for &(hwnd, r) in denied {
            match self.windows.iter_mut().find(|w| w.hwnd == hwnd) {
                Some(w) => {
                    w.live = true;
                    w.change(WindowState::Shown, now_ms);
                    w.note(r, now_ms);
                }
                None => self.windows.push(DeniedWindow {
                    hwnd,
                    live: true,
                    main: true,
                    state: WindowState::Shown,
                    seen: vec![(r, now_ms)],
                }),
            }
        }
        self.forget_old(now_ms);
    }

    // PRIVACY: a window that is excluded, or that nobody could check while it was shown, is watched while it is minimized or cloaked, so that its way back is hidden too; a hidden one only if it was watched before.
    pub fn scanned_unshown(&mut self, unshown: &[UnshownWindow], allowed: &[isize], now_ms: i64) {
        let mut known: HashSet<isize> = allowed
            .iter()
            .copied()
            .filter(|&h| !self.windows.iter().any(|w| w.live && w.hwnd == h))
            .collect();
        for u in unshown {
            if !u.certain && self.allowed.contains(&u.hwnd) {
                known.insert(u.hwnd);
                continue;
            }
            match self.windows.iter_mut().find(|w| w.hwnd == u.hwnd) {
                Some(w) => {
                    w.live = true;
                    w.main = true;
                    w.change(u.state, now_ms);
                }
                None if u.state == WindowState::Hidden => {}
                None => self.windows.push(DeniedWindow {
                    hwnd: u.hwnd,
                    live: true,
                    main: true,
                    state: u.state,
                    seen: Vec::new(),
                }),
            }
        }
        self.windows.retain(|w| w.live || !w.seen.is_empty());
        self.allowed = known;
    }

    // PRIVACY: what was allowed under other privacy settings says nothing about the new ones.
    pub fn forget_allowed(&mut self) {
        self.allowed.clear();
    }

    pub fn note_denied_tab(&mut self, found: bool) {
        self.denied_tab = found;
    }

    pub fn watches(&self, hwnd: isize) -> bool {
        self.windows.iter().any(|w| w.live && w.hwnd == hwnd)
    }

    pub fn note_shown(&mut self, hwnd: isize, r: Rect, now_ms: i64) {
        match self.windows.iter_mut().find(|w| w.hwnd == hwnd) {
            Some(w) => {
                w.live = true;
                w.change(WindowState::Shown, now_ms);
                w.note(r, now_ms);
            }
            None => self.windows.push(DeniedWindow {
                hwnd,
                live: true,
                main: true,
                state: WindowState::Shown,
                seen: vec![(r, now_ms)],
            }),
        }
    }

    pub fn note_states(
        &mut self,
        now_ms: i64,
        state_of: impl Fn(isize) -> WindowState,
        is_main: impl Fn(isize) -> bool,
    ) {
        for w in self.windows.iter_mut().filter(|w| w.live) {
            let state = state_of(w.hwnd);
            if state != w.state {
                w.main = state == WindowState::Minimized
                    || w.state == WindowState::Minimized
                    || is_main(w.hwnd);
                w.change(state, now_ms);
            }
        }
    }

    // PRIVACY: a thumbnail can show every window that is on a desktop or in the taskbar.
    pub fn has_thumbnails(&self) -> bool {
        self.denied_tab || self.windows.iter().any(|w| {
            w.live
                && matches!(
                    w.state,
                    WindowState::Shown | WindowState::Minimized | WindowState::Cloaked
                )
        })
    }

    pub fn note_surfaces(&mut self, surfaces: &[Rect], now_ms: i64) {
        for &r in surfaces {
            match self.windows.iter_mut().find(|w| w.hwnd == SURFACES) {
                Some(w) => w.note(r, now_ms),
                None => self.windows.push(DeniedWindow {
                    hwnd: SURFACES,
                    live: false,
                    main: false,
                    state: WindowState::Gone,
                    seen: vec![(r, now_ms)],
                }),
            }
        }
    }

    fn forget_old(&mut self, now_ms: i64) {
        self.windows.retain_mut(|w| {
            w.seen.retain(|&(_, at)| now_ms - at <= Self::KEEP_MS);
            !w.seen.is_empty() || !matches!(w.state, WindowState::Shown | WindowState::Gone)
        });
    }

    pub fn tracked(&self) -> usize {
        self.windows.iter().map(|w| w.seen.len()).sum()
    }

    // PRIVACY: a denied window stays masked where it was seen in the last KEEP_MS, so a drag, a resize or the closing animation cannot show it beside its mask.
    pub fn refresh(
        &mut self,
        now_ms: i64,
        bounds_of: impl Fn(isize) -> Option<Rect>,
    ) -> Vec<Rect> {
        for w in self.windows.iter_mut().filter(|w| w.live && w.state == WindowState::Shown) {
            if let Some(r) = bounds_of(w.hwnd) {
                w.note(r, now_ms);
            }
        }
        self.forget_old(now_ms);
        self.windows
            .iter()
            .filter(|w| !w.seen.is_empty())
            .map(|w| {
                w.seen
                    .iter()
                    .fold(Rect::default(), |u, &(r, _)| DirtyMapper::union(u, r))
            })
            .collect()
    }
}

impl DeniedWindow {
    // PRIVACY: Windows draws a window outside its bounds on its way from and to the taskbar or another desktop, on any screen, and tells nobody where, so everything is masked for KEEP_MS.
    fn change(&mut self, state: WindowState, now_ms: i64) {
        let was = std::mem::replace(&mut self.state, state);
        if was == state || (was != WindowState::Shown && state != WindowState::Shown) {
            return;
        }
        if let Some(last) = self.seen.iter_mut().max_by_key(|(_, at)| *at) {
            last.1 = now_ms;
        }
        if self.main && state != WindowState::Gone {
            self.note(MASK_EVERYTHING, now_ms);
        }
    }

    fn note(&mut self, r: Rect, now_ms: i64) {
        match self.seen.iter_mut().find(|(seen, _)| *seen == r) {
            Some((_, at)) => *at = now_ms,
            None => self.seen.push((r, now_ms)),
        }
    }
}

pub type ForegroundCallback = Arc<dyn Fn(Option<&WindowInfo>) + Send + Sync>;

struct GuardInner {
    settings: Arc<dyn Fn() -> Settings + Send + Sync>,
    session_locked: Arc<dyn Fn() -> bool + Send + Sync>,
    monitors: Arc<dyn Fn() -> Vec<(i32, Rect)> + Send + Sync>,
    install_dir: String,
    own_pid: u32,
    stop: AtomicBool,
    wake: Mutex<bool>,
    wake_cv: Condvar,
    snapshot: Mutex<Arc<GuardSnapshot>>,
    // LOCK: denied, then shell; never the other way round.
    denied: Mutex<DeniedTrail>,
    shell: Mutex<ShellSurfaces>,
    surface_since_ms: AtomicI64,
    fg_epoch: AtomicI64,
    fg_events: Mutex<VecDeque<FgEvent>>,
    last_scan_ms: AtomicU64,
    last_badge_ms: AtomicU64,
    last_password_ms: AtomicU64,
    password_probe_failures: AtomicI64,
    password_warn_at: AtomicI64,
    fg_listeners: Mutex<Vec<ForegroundCallback>>,
    probes_paused: Mutex<Option<ProbesPaused>>,
}

type ProbesPaused = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct GuardrailService {
    inner: Arc<GuardInner>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl GuardrailService {
    pub fn new(
        settings: impl Fn() -> Settings + Send + Sync + 'static,
        session_locked: impl Fn() -> bool + Send + Sync + 'static,
        monitors: impl Fn() -> Vec<(i32, Rect)> + Send + Sync + 'static,
        install_dir: &Path,
    ) -> Arc<Self> {
        let mut dir = install_dir
            .to_string_lossy()
            .trim_end_matches('\\')
            .to_string();
        dir.push('\\');
        Arc::new(Self {
            inner: Arc::new(GuardInner {
                settings: Arc::new(settings),
                session_locked: Arc::new(session_locked),
                monitors: Arc::new(monitors),
                install_dir: dir,
                own_pid: current_process_id(),
                stop: AtomicBool::new(false),
                wake: Mutex::new(false),
                wake_cv: Condvar::new(),
                snapshot: Mutex::new(Arc::new(GuardSnapshot::closed())),
                denied: Mutex::new(DeniedTrail::default()),
                shell: Mutex::new(ShellSurfaces::default()),
                surface_since_ms: AtomicI64::new(0),
                fg_epoch: AtomicI64::new(0),
                fg_events: Mutex::new(VecDeque::new()),
                last_scan_ms: AtomicU64::new(0),
                last_badge_ms: AtomicU64::new(0),
                last_password_ms: AtomicU64::new(0),
                password_probe_failures: AtomicI64::new(0),
                password_warn_at: AtomicI64::new(i64::MIN),
                fg_listeners: Mutex::new(Vec::new()),
                probes_paused: Mutex::new(None),
            }),
            thread: Mutex::new(None),
        })
    }

    pub fn set_probes_paused(&self, paused: impl Fn() -> bool + Send + Sync + 'static) {
        *self
            .inner
            .probes_paused
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(paused));
    }

    pub fn on_foreground_changed(&self, cb: ForegroundCallback) {
        self.inner
            .fg_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(cb);
    }

    pub fn start(self: &Arc<Self>) {
        let mut slot = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return;
        }
        let inner = self.inner.clone();
        *slot = thread::Builder::new()
            .name("guardrails".to_string())
            .spawn(move || run_guardrails(inner))
            .ok();
    }

    pub fn last_scan_ms(&self) -> f64 {
        f64::from_bits(self.inner.last_scan_ms.load(Ordering::Acquire))
    }

    pub fn last_badge_ms(&self) -> f64 {
        f64::from_bits(self.inner.last_badge_ms.load(Ordering::Acquire))
    }

    pub fn last_password_ms(&self) -> f64 {
        f64::from_bits(self.inner.last_password_ms.load(Ordering::Acquire))
    }

    pub fn password_probe_failures(&self) -> i64 {
        self.inner.password_probe_failures.load(Ordering::Acquire)
    }

    pub fn current(&self, max_age_ms: i64) -> Arc<GuardSnapshot> {
        let s = self
            .inner
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // PRIVACY: fail closed with a closed sentinel if the guardrail snapshot is older than `max_age_ms`.
        if !s.is_closed_sentinel && tick_count64().saturating_sub(s.taken_at_ms) <= max_age_ms {
            s
        } else {
            Arc::new(GuardSnapshot::closed())
        }
    }

    pub fn set_snapshot_for_test(&self, snap: GuardSnapshot) {
        *self.inner.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(snap);
    }

    pub fn current_for_keyframe(&self, max_age_ms: i64) -> GuardSnapshot {
        let s = self.current(max_age_ms);
        Self::fresh_for_grab(
            &s,
            self.inner.fg_epoch.load(Ordering::Acquire),
            WindowInspector::foreground_root(),
        )
    }

    pub const GRAB_MAX_AGE_MS: i64 = 1_000;

    pub fn grab_still_allowed(&self, a: &GrabApproval) -> bool {
        Self::approval_holds(
            a,
            &self.current(2000),
            &self.denied_rects(),
            self.inner.fg_epoch.load(Ordering::Acquire),
            WindowInspector::foreground_root(),
            tick_count64(),
        )
    }

    pub fn denied_rects(&self) -> Vec<Rect> {
        let mut trail = self.inner.denied.lock().unwrap_or_else(|e| e.into_inner());
        let now = tick_count64();
        // PRIVACY: a helper window of a few pixels that blinks shows nothing and must not keep the replay black.
        trail.note_states(now, WindowInspector::state, |h| {
            WindowInspector::is_main_window(h)
                && WindowInspector::try_get_bounds(h).is_some_and(WindowInspector::is_visible_size)
        });
        if trail.has_thumbnails() {
            let surfaces = self.inner.shell.lock().unwrap_or_else(|e| e.into_inner()).visible();
            trail.note_surfaces(&surfaces, now);
        }
        trail.refresh(now, WindowInspector::try_get_bounds)
    }

    pub const SURFACE_STUCK_MS: i64 = 30_000;

    pub fn surface_stuck(&self) -> bool {
        self.surface_open_since()
            .is_some_and(|since| tick_count64() - since >= Self::SURFACE_STUCK_MS)
    }

    pub fn surface_open_since(&self) -> Option<i64> {
        Some(self.inner.surface_since_ms.load(Ordering::Acquire)).filter(|&since| since != 0)
    }

    pub fn surface_since(since: i64, open: bool, now_ms: i64) -> i64 {
        match (open, since) {
            (false, _) => 0,
            (true, 0) => now_ms,
            (true, s) => s,
        }
    }

    // PRIVACY: a window that opens without taking the focus (a chat popup) is judged when Windows reports it, not at the next scan up to 500 ms later.
    pub fn on_window_shown(&self, hwnd: isize) {
        if self.inner.stop.load(Ordering::Acquire) || WindowInspector::state(hwnd) != WindowState::Shown {
            return;
        }
        let (Some(w), Some(r)) = (WindowInspector::describe(hwnd), WindowInspector::try_get_bounds(hwnd)) else {
            return;
        };
        let privacy = (self.inner.settings)().privacy;
        let owner = WindowInspector::titled_owner(hwnd).map_or(0, |(h, _)| h);
        let certain = GuardrailPolicy::match_deny_lists(&w, &privacy) != GuardReason::None
            || (privacy.browser_badge_detection && GuardrailPolicy::is_private_firefox(&w));
        {
            let mut trail = self.inner.denied.lock().unwrap_or_else(|e| e.into_inner());
            if certain || (owner != 0 && trail.watches(owner)) {
                trail.note_shown(hwnd, r, tick_count64());
            } else if !GuardrailPolicy::is_chromium_browser(w.process_name()) {
                return;
            }
        }
        self.wake();
    }

    // PRIVACY: a tab switch changes only the title, so a window that becomes excluded by it is hidden at once, not at the next scan up to 500 ms later.
    pub fn on_title_changed(&self, hwnd: isize) {
        if self.inner.stop.load(Ordering::Acquire) {
            return;
        }
        let privacy = (self.inner.settings)().privacy;
        if privacy.deny_title_patterns.iter().all(|t| t.trim().is_empty()) || WindowInspector::state(hwnd) != WindowState::Shown {
            return;
        }
        let (Some(w), Some(r)) = (WindowInspector::describe(hwnd), WindowInspector::try_get_bounds(hwnd)) else {
            return;
        };
        if GuardrailPolicy::match_deny_lists(&w, &privacy) == GuardReason::None {
            return;
        }
        self.inner.denied.lock().unwrap_or_else(|e| e.into_inner()).note_shown(hwnd, r, tick_count64());
        self.wake();
    }

    #[doc(hidden)]
    pub fn set_shell_for_test(&self, shell: ShellSurfaces) {
        *self.inner.shell.lock().unwrap_or_else(|e| e.into_inner()) = shell;
    }

    #[doc(hidden)]
    pub fn set_denied_for_test(&self, denied: &[(isize, Rect)]) {
        self.inner
            .denied
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .scanned(denied, tick_count64());
    }

    // PRIVACY: a queued screenshot is dropped when the window in front, the guard result or the screen changed after it was approved, or when it waited too long.
    pub fn approval_holds(
        a: &GrabApproval,
        s: &GuardSnapshot,
        denied: &[Rect],
        fg_epoch_now: i64,
        foreground_now: isize,
        now_ms: i64,
    ) -> bool {
        now_ms - a.at_ms <= Self::GRAB_MAX_AGE_MS
            && a.fg_epoch == fg_epoch_now
            && a.hwnd == foreground_now
            && !s.is_closed_sentinel
            && !s.probes_off
            && (a.mask_only || s.decision.allow)
            && s.per_monitor
                .get(&a.monitor)
                .is_some_and(|m| !m.denied_visible)
            && !denied.iter().any(|&r| intersects(r, a.bounds))
    }

    // PRIVACY: the replay goes on while a window that forbids screenshots is visible, so the password fields still need their boxes.
    pub fn password_fields_wanted(d: &GuardDecision) -> bool {
        d.allow || d.reason == GuardReason::DisplayAffinity
    }

    pub fn unscanned_foreground(&self, s: &GuardSnapshot) -> Option<Rect> {
        if s.is_closed_sentinel {
            return None;
        }
        let fg = WindowInspector::foreground_root();
        let bounds = if fg != 0 {
            WindowInspector::try_get_bounds(fg)
        } else {
            None
        };
        Self::unscanned_foreground_pure(s, self.inner.fg_epoch.load(Ordering::Acquire), fg, bounds)
    }

    pub fn unscanned_foreground_pure(
        s: &GuardSnapshot,
        fg_epoch_now: i64,
        foreground_now: isize,
        foreground_bounds: Option<Rect>,
    ) -> Option<Rect> {
        if foreground_now == 0 || s.is_closed_sentinel {
            return None;
        }
        let fresh = Self::fresh_for_grab(s, fg_epoch_now, foreground_now);
        if fresh.decision.reason != GuardReason::ForegroundChanged {
            return None;
        }
        // PRIVACY: if foreground moved since the last scan, mask the new window (or the whole desktop if bounds fail) until rescanned.
        Some(foreground_bounds.unwrap_or(MASK_EVERYTHING))
    }

    pub fn audio_now(&self) -> AudioVerdict {
        let s = self.current(2000);
        let epoch = self.inner.fg_epoch.load(Ordering::Acquire);
        let ev = self
            .inner
            .fg_events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .rev()
            .find(|e| e.epoch == epoch)
            .cloned();
        Self::audio_now_with_event(&s, epoch, ev.as_ref())
    }

    pub fn audio_now_pure(s: &GuardSnapshot, fg_epoch_now: i64) -> AudioVerdict {
        Self::audio_now_with_event(s, fg_epoch_now, None)
    }

    pub fn audio_now_with_event(
        s: &GuardSnapshot,
        fg_epoch_now: i64,
        ev: Option<&FgEvent>,
    ) -> AudioVerdict {
        // PRIVACY: fail closed as Blocked when the guardrail snapshot is a closed sentinel.
        if s.is_closed_sentinel {
            return AudioVerdict {
                gate: AudioGate::Blocked,
                app: String::new(),
                epoch: fg_epoch_now,
                hwnd: ev.map_or(0, |e| e.hwnd),
            };
        }
        if s.fg_epoch != fg_epoch_now {
            if let Some(e) = ev.filter(|e| e.epoch == fg_epoch_now) {
                return AudioVerdict {
                    gate: e.gate,
                    app: e.app.clone(),
                    epoch: fg_epoch_now,
                    hwnd: e.hwnd,
                };
            }
            return AudioVerdict {
                gate: AudioGate::Unknown,
                app: app_name(
                    s.foreground
                        .as_ref()
                        .map(|w| w.exe_path.as_str())
                        .unwrap_or(""),
                ),
                epoch: fg_epoch_now,
                hwnd: 0,
            };
        }
        AudioVerdict {
            gate: if Self::blocks_audio(s.decision.reason) {
                AudioGate::Blocked
            } else {
                AudioGate::Allowed
            },
            app: app_name(
                s.foreground
                    .as_ref()
                    .map(|w| w.exe_path.as_str())
                    .unwrap_or(""),
            ),
            epoch: s.fg_epoch,
            hwnd: s.foreground.as_ref().map_or(0, |w| w.hwnd),
        }
    }

    pub fn static_audio_gate(
        fg: Option<&WindowInfo>,
        privacy: &br_contracts::PrivacySettings,
        session_locked: bool,
        any_affinity: bool,
    ) -> AudioGate {
        // PRIVACY: defer Chromium audio gating to Unknown until UIA confirms the window is not private.
        if let Some(w) = fg
            && privacy.browser_badge_detection
            && GuardrailPolicy::is_chromium_browser(w.process_name())
        {
            return AudioGate::Unknown;
        }
        let d = GuardrailPolicy::evaluate(
            fg,
            privacy,
            session_locked,
            any_affinity,
            BadgeResult::NotBrowser,
        );
        if Self::blocks_audio(d.reason) {
            AudioGate::Blocked
        } else {
            AudioGate::Allowed
        }
    }

    pub fn blocks_audio(r: GuardReason) -> bool {
        !matches!(
            r,
            GuardReason::None | GuardReason::NoForeground | GuardReason::KeyLocked
        )
    }

    pub fn fresh_for_grab(
        s: &GuardSnapshot,
        fg_epoch_now: i64,
        foreground_now: isize,
    ) -> GuardSnapshot {
        if s.is_closed_sentinel {
            return s.clone();
        }
        // PRIVACY: fail closed when probes were paused or foreground changed since the snapshot was taken.
        if s.probes_off {
            return GuardSnapshot::closed();
        }
        let fg_hwnd = s.foreground.as_ref().map(|w| w.hwnd).unwrap_or(0);
        if s.fg_epoch != fg_epoch_now || fg_hwnd != foreground_now {
            GuardSnapshot::foreground_moved()
        } else {
            s.clone()
        }
    }

    pub fn on_foreground_event(&self) {
        self.on_foreground_event_with(WindowInspector::foreground());
    }

    pub fn on_foreground_event_with(&self, fg: Option<WindowInfo>) {
        let epoch = self.inner.fg_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        let settings = (self.inner.settings)();
        let any_affinity = self
            .inner
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .any_affinity;
        let gate = Self::static_audio_gate(
            fg.as_ref(),
            &settings.privacy,
            (self.inner.session_locked)(),
            any_affinity,
        );
        self.note_fg_event(FgEvent {
            epoch,
            hwnd: fg.as_ref().map_or(0, |w| w.hwnd),
            app: app_name(fg.as_ref().map_or("", |w| w.exe_path.as_str())),
            gate,
        });
        self.wake();
    }

    fn note_fg_event(&self, ev: FgEvent) {
        let mut q = self
            .inner
            .fg_events
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        q.push_back(ev);
        while q.len() > FG_EVENTS_KEEP {
            q.pop_front();
        }
    }

    pub fn refresh(&self) {
        self.wake();
    }

    fn wake(&self) {
        if self.inner.stop.load(Ordering::Acquire) {
            return;
        }
        let mut w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
        *w = true;
        self.inner.wake_cv.notify_one();
    }

    pub fn warn_due(last_warn_at: i64, now: i64) -> bool {
        last_warn_at == i64::MIN || now.saturating_sub(last_warn_at) >= 600_000
    }

    pub fn stop(&self) {
        if self.inner.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        {
            let mut w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
            *w = true;
            self.inner.wake_cv.notify_all();
        }
        // LOCK: take the JoinHandle and release `self.thread` before waiting up to `STOP_WAIT` so a slow UIA call cannot deadlock stop().
        let taken = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = taken
            && h.thread().id() != thread::current().id()
            && !crate::util::join_within(h, Self::STOP_WAIT)
        {
            AgentLog::warn(&format!(
                "guard thread still busy after {} ms (UI Automation call), not waiting",
                Self::STOP_WAIT.as_millis()
            ));
        }
    }

    pub const STOP_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);
}

impl Drop for GuardrailService {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) fn app_name(exe: &str) -> String {
    if exe.is_empty() {
        return String::new();
    }
    Path::new(exe)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

fn run_guardrails(inner: Arc<GuardInner>) {
    // SAFETY: initializes COM as MTA on this dedicated guardrail thread for UI Automation.
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let mut badge: Option<BrowserBadgeDetector> = None;
    let mut passwords: Option<PasswordFieldProbe> = None;
    let mut last_fg: isize = -1;
    let mut judged_with = None;

    while !inner.stop.load(Ordering::Acquire) {
        // PRIVACY: read before the settings, so a scan with older settings never counts as one from after the change.
        let epoch = inner.fg_epoch.load(Ordering::Acquire);
        let s = (inner.settings)();
        if (s.privacy.browser_badge_detection || s.privacy.record_site) && badge.is_none() {
            match BrowserBadgeDetector::new() {
                Ok(b) => badge = Some(b),
                Err(e) => AgentLog::warn_err("UI Automation unavailable", &e),
            }
        }
        let probes_off = inner
            .probes_paused
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .is_some_and(|f| f());
        let t0 = Instant::now();
        let fg = WindowInspector::foreground();
        let monitors = (inner.monitors)();

        let scan = if s.privacy.browser_badge_detection && !probes_off {
            WindowInspector::scan(
                &s.privacy,
                &inner.install_dir,
                inner.own_pid,
                &monitors,
                Some(|w: &WindowInfo| {
                    let probe = badge.as_mut().map(|b| move |h: isize| b.check(h));
                    GuardrailPolicy::hides_browser_window(w, probe)
                }),
            )
        } else if s.privacy.browser_badge_detection {
            WindowInspector::scan(
                &s.privacy,
                &inner.install_dir,
                inner.own_pid,
                &monitors,
                Some(|w: &WindowInfo| {
                    GuardrailPolicy::hides_browser_window(w, Some(|_| BadgeResult::NotChecked))
                }),
            )
        } else {
            WindowInspector::scan::<fn(&WindowInfo) -> bool>(
                &s.privacy,
                &inner.install_dir,
                inner.own_pid,
                &monitors,
                None,
            )
        };
        inner.last_scan_ms.store(
            (t0.elapsed().as_secs_f64() * 1000.0).to_bits(),
            Ordering::Release,
        );

        let mut badge_result = BadgeResult::NotBrowser;
        if let Some(ref fg_w) = fg
            && s.privacy.browser_badge_detection
            && GuardrailPolicy::is_chromium_browser(fg_w.process_name())
        {
            if probes_off {
                badge_result = BadgeResult::NotChecked;
            } else if let Some(ref mut b) = badge {
                badge_result = b.check(fg_w.hwnd);
                inner
                    .last_badge_ms
                    .store(b.last_check_ms().to_bits(), Ordering::Release);
            } else {
                badge_result = BadgeResult::CheckFailed;
            }
        }

        // PRIVACY: never read or store the address-bar site for a private browser window.
        let mut site = String::new();
        if let Some(ref fg_w) = fg
            && s.privacy.record_site
            && !probes_off
            && badge_result != BadgeResult::Private
            && GuardrailPolicy::is_chromium_browser(fg_w.process_name())
            && let Some(ref mut b) = badge
        {
            site = b.read_site(fg_w.hwnd);
        }

        let mut decision = GuardrailPolicy::evaluate(
            fg.as_ref(),
            &s.privacy,
            (inner.session_locked)(),
            scan.any_affinity,
            badge_result,
        );
        let mut secrets = None;
        let mut unanswered = false;
        if s.privacy.redact_passwords && GuardrailService::password_fields_wanted(&decision) && !probes_off
            && let Some(ref fg_w) = fg
        {
            if passwords.is_none() {
                match PasswordFieldProbe::new() {
                    Ok(p) => passwords = Some(p),
                    Err(e) => {
                        AgentLog::warn_err("UI Automation unavailable for password fields", &e);
                    }
                }
            }
            if let Some(ref mut p) = passwords {
                secrets = p.find_for(fg_w.hwnd, &fg_w.title);
                inner
                    .last_password_ms
                    .store(p.last_ms().to_bits(), Ordering::Release);
                // PRIVACY: nothing is saved from a window that did not answer, because its password fields are unknown.
                unanswered = p.unanswered();
                if p.failed() {
                    let count = inner
                        .password_probe_failures
                        .fetch_add(1, Ordering::AcqRel)
                        + 1;
                    let now = tick_count64();
                    let prev = inner.password_warn_at.load(Ordering::Acquire);
                    if GuardrailService::warn_due(prev, now) {
                        inner.password_warn_at.store(now, Ordering::Release);
                        let masked = if unanswered {
                            "nothing is saved until it answers"
                        } else if secrets.as_ref().is_some_and(|b| !b.is_empty()) {
                            "only the password fields found before are masked"
                        } else {
                            "its password fields are not masked"
                        };
                        AgentLog::warn(&format!(
                            "password field search failed for the window in front or the one behind it (UI Automation); {masked} ({count} failures so far)"
                        ));
                    }
                }
            }
        }
        if unanswered {
            decision = GuardDecision::deny(GuardReason::NotResponding);
        }

        // PRIVACY: mask the foreground window in replay whenever badge detection returns Private, CheckFailed, or NotChecked.
        let mut denied = scan.denied;
        if (unanswered || GuardrailPolicy::badge_hides(badge_result))
            && let Some(ref fg_w) = fg
            && WindowInspector::state(fg_w.hwnd) == WindowState::Shown
            && let Some(fr) = WindowInspector::try_get_bounds(fg_w.hwnd)
        {
            denied.push((fg_w.hwnd, fr));
        }
        if unanswered
            && let Some(ref fg_w) = fg
            && let Some((owner, _)) = WindowInspector::titled_owner(fg_w.hwnd)
            && WindowInspector::state(owner) == WindowState::Shown
            && let Some(r) = WindowInspector::try_get_bounds(owner)
        {
            denied.push((owner, r));
        }
        let masks = denied.iter().map(|&(_, r)| r).collect();
        let denied_tab = ShellSurfaces::denied_tab(&s.privacy);
        let judged_by = (
            s.privacy.browser_badge_detection,
            s.privacy.deny_processes.clone(),
            s.privacy.deny_path_prefixes.clone(),
            s.privacy.deny_title_patterns.clone(),
        );
        let watching = {
            let mut trail = inner.denied.lock().unwrap_or_else(|e| e.into_inner());
            let now = tick_count64();
            if judged_with.as_ref().is_some_and(|p| *p != judged_by) {
                trail.forget_allowed();
            }
            judged_with = Some(judged_by);
            trail.scanned(&denied, now);
            trail.note_denied_tab(denied_tab);
            trail.scanned_unshown(&scan.unshown, &scan.allowed, now);
            trail.has_thumbnails()
        };
        let mut open = false;
        if watching {
            let fresh = inner.shell.lock().unwrap_or_else(|e| e.into_inner()).fresh();
            let found = fresh.find_others();
            open = found.visible().contains(&MASK_EVERYTHING);
            *inner.shell.lock().unwrap_or_else(|e| e.into_inner()) = found;
        }
        let since = inner.surface_since_ms.load(Ordering::Acquire);
        inner
            .surface_since_ms
            .store(GuardrailService::surface_since(since, open, tick_count64()), Ordering::Release);

        let fg_hwnd = fg.as_ref().map(|w| w.hwnd).unwrap_or(0);
        let snap = Arc::new(GuardSnapshot {
            taken_at_ms: tick_count64(),
            foreground: fg.clone(),
            decision,
            badge: badge_result,
            any_affinity: scan.any_affinity,
            mask_rects: masks,
            per_monitor: scan.per_monitor,
            site,
            secrets,
            fg_epoch: epoch,
            is_closed_sentinel: false,
            probes_off,
        });
        *inner.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = snap;

        if fg_hwnd != last_fg {
            last_fg = fg_hwnd;
            // LOCK: clone listeners and release `fg_listeners` before invoking callbacks so callbacks cannot deadlock.
            let listeners = inner
                .fg_listeners
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            for cb in listeners {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    cb(fg.as_ref());
                }));
            }
        }

        let mut w = inner.wake.lock().unwrap_or_else(|e| e.into_inner());
        if !*w && !inner.stop.load(Ordering::Acquire) {
            let (mut g, _) = inner
                .wake_cv
                .wait_timeout(w, Duration::from_millis(500))
                .unwrap_or_else(|e| e.into_inner());
            *g = false;
        } else {
            *w = false;
        }
    }

    drop(badge);
    drop(passwords);
    if com_ok {
        // SAFETY: paired with CoInitializeEx on this thread after `badge` and `passwords` COM objects are dropped.
        unsafe { CoUninitialize() };
    }
}
