// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! UI Automation search for password fields (`IsPassword`) in a window (`PasswordFieldProbe.cs`).

use std::ffi::c_void;
use std::time::Instant;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationCondition, TreeScope_Descendants,
    UIA_IsPasswordPropertyId,
};

use crate::guardrails::ui_automation::{client, is_hung, timed};
use crate::guardrails::{WindowInspector, WindowState};
use crate::native::{Rect, liveness_now_ms, tick_count64};
use crate::util::AgentLog;

pub struct PasswordFieldProbe {
    uia: IUIAutomation,
    cond: IUIAutomationCondition,
    boxes: PasswordBoxes,
    behind: PasswordBoxes,
    last_ms: f64,
}

enum Answer {
    Found(Vec<Rect>),
    Failed,
    Silent,
}

pub struct PasswordBoxes {
    last_hwnd: isize,
    last_at: i64,
    last: Option<Vec<Rect>>,
    last_title: u64,
    pending_title: Option<(u64, i64)>,
    failures: u32,
    unanswered: bool,
    found_at: i64,
    found_bounds: Option<Rect>,
}

impl Default for PasswordBoxes {
    fn default() -> Self {
        Self {
            last_hwnd: 0,
            last_at: i64::MIN,
            last: Some(Vec::new()),
            last_title: 0,
            pending_title: None,
            failures: 0,
            unanswered: false,
            found_at: i64::MIN,
            found_bounds: None,
        }
    }
}

impl PasswordBoxes {
    pub const RETRY_MS: i64 = 1_000;
    pub const QUICK_RETRIES: u32 = 3;
    pub const KEEP_MS: i64 = 60_000;

    pub fn failed(&self) -> bool {
        self.failures > 0
    }

    // PRIVACY: after a failed search the boxes found before stay, but only for the same window and title, while the window has not moved, and for at most KEEP_MS of time awake. `now` gives the time with and without sleep.
    pub fn find(
        &mut self,
        now: &dyn Fn() -> (i64, i64),
        hwnd: isize,
        title: &str,
        bounds: Option<Rect>,
        search: impl FnOnce() -> Option<Vec<Rect>>,
    ) -> Option<Vec<Rect>> {
        let (at, awake) = now();
        let th = title_hash(title);
        let same_hwnd = hwnd == self.last_hwnd && self.last_at != i64::MIN;
        let same_title = th == self.last_title;
        let since_change = if same_title {
            self.pending_title = None;
            0
        } else {
            match self.pending_title {
                Some((h, t)) if h == th => at.saturating_sub(t),
                _ => {
                    self.pending_title = Some((th, at));
                    0
                }
            }
        };
        let since_search = at.saturating_sub(self.last_at);
        let retry = same_hwnd
            && same_title
            && (1..=Self::QUICK_RETRIES).contains(&self.failures)
            && since_search >= Self::RETRY_MS;
        if retry || PasswordFieldProbe::due(same_hwnd, same_title, since_search, since_change) {
            let found = search();
            self.last_at = at;
            if found.is_some() {
                self.failures = 0;
                self.found_at = awake;
                self.found_bounds = bounds;
                self.last = found;
            } else {
                self.last_at = now().0;
                self.failures = if same_hwnd { self.failures.saturating_add(1) } else { 1 };
                if !same_hwnd || !same_title {
                    self.last = None;
                }
            }
            self.last_hwnd = hwnd;
            self.last_title = th;
            self.pending_title = None;
        }
        if self.failed()
            && (bounds.is_none()
                || bounds != self.found_bounds
                || awake.saturating_sub(self.found_at) >= Self::KEEP_MS)
        {
            self.last = None;
        }
        self.last.clone()
    }
}

impl PasswordFieldProbe {
    pub const MAX_FIELDS: i32 = 32;
    pub const MIN_INTERVAL_MS: i64 = 1000;
    pub const REPROBE_MS: i64 = 5_000;
    pub const TITLE_SETTLE_MS: i64 = 1_000;

    pub fn due(
        same_hwnd: bool,
        same_title: bool,
        ms_since_search: i64,
        ms_since_title_change: i64,
    ) -> bool {
        if !same_hwnd {
            return true;
        }
        if !same_title {
            return ms_since_title_change >= Self::TITLE_SETTLE_MS
                && ms_since_search >= Self::MIN_INTERVAL_MS;
        }
        ms_since_search >= Self::REPROBE_MS
    }

    pub fn new() -> Result<Self, String> {
        let uia = client()?;
        // SAFETY: `uia` is a live IUIAutomation on this MTA thread and `VARIANT::from(true)` is a valid VT_BOOL.
        let cond = unsafe {
            uia.CreatePropertyCondition(UIA_IsPasswordPropertyId, &VARIANT::from(true))
        }
        .map_err(|e| format!("CreatePropertyCondition IsPassword: {e}"))?;
        Ok(Self {
            uia,
            cond,
            boxes: PasswordBoxes::default(),
            behind: PasswordBoxes::default(),
            last_ms: 0.0,
        })
    }

    pub fn last_ms(&self) -> f64 {
        self.last_ms
    }

    pub fn failed(&self) -> bool {
        self.boxes.failed() || self.behind.failed()
    }

    // PRIVACY: true while a window did not answer the last search; the caller saves nothing from it, because its password fields are unknown.
    pub fn unanswered(&self) -> bool {
        self.boxes.unanswered || self.behind.unanswered
    }

    // PRIVACY: a bubble or dialog in front leaves the window that owns it visible, so that window is searched too. It is one more window at the same pace, only while such a popup is in front.
    pub fn find_for(&mut self, hwnd: isize, title: &str) -> Option<Vec<Rect>> {
        let Self { uia, cond, boxes, behind, last_ms } = self;
        let mut ms = None;
        let mut search = |boxes: &mut PasswordBoxes, hwnd: isize, title: &str| {
            let bounds = WindowInspector::try_get_bounds(hwnd);
            let mut silent = None;
            let found = boxes.find(&|| (tick_count64(), liveness_now_ms()), hwnd, title, bounds, || {
                let t0 = Instant::now();
                let r = if is_hung(hwnd) { Answer::Silent } else { Self::probe(uia, cond, hwnd) };
                *ms.get_or_insert(0.0) += t0.elapsed().as_secs_f64() * 1000.0;
                silent = Some(matches!(r, Answer::Silent));
                match r {
                    Answer::Found(list) => Some(list),
                    Answer::Failed | Answer::Silent => None,
                }
            });
            if let Some(silent) = silent {
                boxes.unanswered = silent;
            }
            found
        };
        let front = search(boxes, hwnd, title);
        let owner = WindowInspector::titled_owner(hwnd).filter(|(h, _)| WindowInspector::state(*h) == WindowState::Shown);
        let back = match owner {
            Some((h, t)) => search(behind, h, &t),
            None => {
                *behind = PasswordBoxes::default();
                None
            }
        };
        if let Some(ms) = ms {
            *last_ms = ms;
        }
        Self::joined(front, back)
    }

    fn joined(front: Option<Vec<Rect>>, back: Option<Vec<Rect>>) -> Option<Vec<Rect>> {
        match (front, back) {
            (Some(mut f), Some(b)) => {
                f.extend(b.into_iter().filter(|r| !f.contains(r)).collect::<Vec<_>>());
                Some(f)
            }
            (f, b) => f.or(b),
        }
    }

    fn probe(uia: &IUIAutomation, cond: &IUIAutomationCondition, hwnd: isize) -> Answer {
        // SAFETY: `uia` is a live IUIAutomation on this MTA thread and ElementFromHandle validates the HWND.
        let (root, silent) = timed("password fields", "opening the window", || unsafe {
            uia.ElementFromHandle(HWND(hwnd as *mut c_void))
        });
        let root = match root {
            Ok(r) => r,
            Err(e) => {
                AgentLog::debug(&format!("uia password search failed: {e}"));
                return if silent { Answer::Silent } else { Answer::Failed };
            }
        };
        // SAFETY: `root` and `cond` are live UIA COM objects on this MTA thread.
        let (array, silent) = timed("password fields", "searching the window", || unsafe {
            root.FindAll(TreeScope_Descendants, cond)
        });
        let array = match array {
            Ok(_) if silent => return Answer::Silent,
            Ok(a) => a,
            Err(e) => {
                AgentLog::debug(&format!("uia password FindAll failed: {e}"));
                return if silent { Answer::Silent } else { Answer::Failed };
            }
        };
        // SAFETY: `array` is a valid IUIAutomationElementArray returned by FindAll.
        let Ok(n) = (unsafe { array.Length() }) else {
            return Answer::Failed;
        };
        if n <= 0 {
            return Answer::Found(Vec::new());
        }
        let mut list = Vec::new();
        for i in 0..n.min(Self::MAX_FIELDS) {
            // SAFETY: `i < n` is within `array`'s reported length.
            let Ok(el) = (unsafe { array.GetElement(i) }) else {
                continue;
            };
            // SAFETY: `el` is a live IUIAutomationElement returned by GetElement.
            if let Ok(rc) = unsafe { el.CurrentBoundingRectangle() } {
                let r = Rect::from_win32(rc);
                if r.width() > 0 && r.height() > 0 {
                    list.push(r);
                }
            }
        }
        Answer::Found(list)
    }
}

fn title_hash(title: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    title.hash(&mut h);
    h.finish()
}
