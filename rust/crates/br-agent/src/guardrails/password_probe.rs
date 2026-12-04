// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! UI Automation search for password fields (`IsPassword`) in a window (`PasswordFieldProbe.cs`).

use std::ffi::c_void;
use std::time::Instant;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCondition, TreeScope_Descendants,
    UIA_IsPasswordPropertyId,
};

use crate::native::{Rect, tick_count64};
use crate::util::AgentLog;

/// Must be created and used on a COM-initialised (MTA) thread.
pub struct PasswordFieldProbe {
    uia: IUIAutomation,
    cond: IUIAutomationCondition,
    last_hwnd: isize,
    last_at: i64,
    last: Option<Vec<Rect>>,
    last_ms: f64,
    /// 0.4.5: title hash at the last search, and a changed title with when it was first seen.
    last_title: u64,
    pending_title: Option<(u64, i64)>,
}

impl PasswordFieldProbe {
    pub const MAX_FIELDS: i32 = 32;
    pub const MIN_INTERVAL_MS: i64 = 1000;
    /// 0.4.5: the same window with the same title is searched again after this long. The
    /// search walks the whole window (web page included in a browser) on the app's UI thread.
    pub const REPROBE_MS: i64 = 5_000;
    /// 0.4.5: a changed title (new page or tab) is searched once it has stayed this long.
    pub const TITLE_SETTLE_MS: i64 = 1_000;

    /// 0.4.5: whether to search again. A new window is searched at once; a changed title once
    /// it settles; otherwise every [`Self::REPROBE_MS`].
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
        let uia: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| format!("CoCreateInstance CUIAutomation: {e}"))?;
        let cond = unsafe {
            uia.CreatePropertyCondition(UIA_IsPasswordPropertyId, &VARIANT::from(true))
        }
        .map_err(|e| format!("CreatePropertyCondition IsPassword: {e}"))?;
        Ok(Self {
            uia,
            cond,
            last_hwnd: 0,
            last_at: i64::MIN,
            last: Some(Vec::new()),
            last_ms: 0.0,
            last_title: 0,
            pending_title: None,
        })
    }

    pub fn last_ms(&self) -> f64 {
        self.last_ms
    }

    /// Password field rectangles (desktop pixels, non-empty) of `hwnd`.
    /// Returns `None` when the search failed (fields unknown), `Some(vec![])` when none found.
    pub fn find(&mut self, hwnd: isize) -> Option<Vec<Rect>> {
        let now = tick_count64();
        if hwnd == self.last_hwnd
            && self.last_at != i64::MIN
            && now.saturating_sub(self.last_at) < Self::MIN_INTERVAL_MS
        {
            return self.last.clone();
        }
        let t0 = Instant::now();
        let r = self.probe(hwnd);
        self.last_ms = t0.elapsed().as_secs_f64() * 1000.0;
        self.last_hwnd = hwnd;
        self.last_at = now;
        self.last = r.clone();
        r
    }

    /// 0.4.5: like [`Self::find`], but searches only when [`Self::due`] says so for `title`.
    pub fn find_for(&mut self, hwnd: isize, title: &str) -> Option<Vec<Rect>> {
        let now = tick_count64();
        let th = title_hash(title);
        let same_hwnd = hwnd == self.last_hwnd && self.last_at != i64::MIN;
        let same_title = th == self.last_title;
        let since_change = if same_title {
            self.pending_title = None;
            0
        } else {
            match self.pending_title {
                Some((h, t)) if h == th => now.saturating_sub(t),
                _ => {
                    self.pending_title = Some((th, now));
                    0
                }
            }
        };
        if !Self::due(
            same_hwnd,
            same_title,
            now.saturating_sub(self.last_at),
            since_change,
        ) {
            return self.last.clone();
        }
        let t0 = Instant::now();
        let r = self.probe(hwnd);
        self.last_ms = t0.elapsed().as_secs_f64() * 1000.0;
        self.last_hwnd = hwnd;
        self.last_at = now;
        self.last_title = th;
        self.pending_title = None;
        self.last = r.clone();
        r
    }

    fn probe(&self, hwnd: isize) -> Option<Vec<Rect>> {
        let root = match unsafe { self.uia.ElementFromHandle(HWND(hwnd as *mut c_void)) } {
            Ok(r) => r,
            Err(e) => {
                AgentLog::debug(&format!("uia password search failed: {e}"));
                return None;
            }
        };
        let array = match unsafe { root.FindAll(TreeScope_Descendants, &self.cond) } {
            Ok(a) => a,
            Err(e) => {
                AgentLog::debug(&format!("uia password FindAll failed: {e}"));
                return None;
            }
        };
        let n = unsafe { array.Length() }.ok()?;
        if n <= 0 {
            return Some(Vec::new());
        }
        let mut list = Vec::new();
        for i in 0..n.min(Self::MAX_FIELDS) {
            let Ok(el) = (unsafe { array.GetElement(i) }) else {
                continue;
            };
            if let Ok(rc) = unsafe { el.CurrentBoundingRectangle() } {
                let r = Rect::from_win32(rc);
                if r.width() > 0 && r.height() > 0 {
                    list.push(r);
                }
            }
        }
        Some(list)
    }
}

fn title_hash(title: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    title.hash(&mut h);
    h.finish()
}
