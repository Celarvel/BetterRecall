// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! UI Automation lookup of Chromium private-mode badges and address-bar site (`BrowserBadgeDetector.cs`).

use std::collections::HashMap;
use std::ffi::c_void;
use std::time::Instant;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCondition, IUIAutomationElement,
    IUIAutomationTreeWalker, TreeScope_Descendants, UIA_ClassNamePropertyId,
    UIA_ControlTypePropertyId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    UIA_NamePropertyId, UIA_ToolBarControlTypeId, UIA_ValueValuePropertyId,
};
use windows::core::BSTR;

use crate::guardrails::policy::{BadgeResult, GuardrailPolicy};
use crate::native::{get_window_text, tick_count64};
use crate::util::AgentLog;

/// Must be created and used on a COM-initialised (MTA) thread.
pub struct BrowserBadgeDetector {
    uia: IUIAutomation,
    badge_condition: IUIAutomationCondition,
    toolbar_condition: IUIAutomationCondition,
    edit_condition: IUIAutomationCondition,
    walker: IUIAutomationTreeWalker,
    /// Per window: result, when it was found, and a hash of the window title then.
    cache: HashMap<isize, (BadgeResult, i64, u64)>,
    sites: HashMap<isize, (String, i64)>,
    last_check_ms: f64,
    short_cache: bool,
}

impl BrowserBadgeDetector {
    pub const BADGE_NAMES: &'static [&'static str] = &[
        "Incognito",
        "InPrivate",
        "InPrivate browsing",
        "Private",
        "Private browsing",
        "Private window",
        "Inkognito",
        "Incógnito",
        "Navigation privée",
        "Privat",
        "Privado",
        "隐身",
        "シークレット",
        "시크릿",
        "Ẩn danh",
        "You're Private",
        "You\u{2019}re Private",
        "Private Browsing",
    ];

    /// 0.4.4 hotfix2: Chromium's profile button (Brave's subclass too). In a private window it
    /// names the mode, not always alone: Brave Nightly says "You're Private", Chrome with two
    /// incognito windows "Incognito (2)". Its name is checked with [`Self::avatar_name_is_private`].
    pub const AVATAR_CLASSES: &'static [&'static str] =
        &["AvatarToolbarButton", "BraveAvatarToolbarButton"];

    /// Lower-case words that mark a private window in a profile-button name.
    pub const PRIVATE_WORDS: &'static [&'static str] = &[
        "incognito",
        "inkognito",
        "incógnito",
        "inprivate",
        "private",
        "privat",
        "privé",
        "privad",
        "privato",
        "prywatn",
        "ẩn danh",
        "riêng tư",
        "隐身",
        "無痕",
        "シークレット",
        "시크릿",
        "инкогнито",
        "приват",
        "gizli",
    ];

    pub fn new() -> Result<Self, String> {
        let uia: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| format!("CoCreateInstance CUIAutomation: {e}"))?;
        let toolbar_condition = unsafe {
            uia.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_ToolBarControlTypeId.0),
            )
        }
        .map_err(|e| format!("CreatePropertyCondition toolbar: {e}"))?;
        let edit_condition = unsafe {
            uia.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_EditControlTypeId.0),
            )
        }
        .map_err(|e| format!("CreatePropertyCondition edit: {e}"))?;

        let mut cond: Option<IUIAutomationCondition> = None;
        let props = Self::BADGE_NAMES
            .iter()
            .map(|&n| (UIA_NamePropertyId, n))
            .chain(
                Self::AVATAR_CLASSES
                    .iter()
                    .map(|&c| (UIA_ClassNamePropertyId, c)),
            );
        for (prop, value) in props {
            let c = unsafe { uia.CreatePropertyCondition(prop, &VARIANT::from(BSTR::from(value))) }
                .map_err(|e| format!("CreatePropertyCondition name: {e}"))?;
            cond = Some(match cond {
                None => c,
                Some(prev) => unsafe { uia.CreateOrCondition(&prev, &c) }
                    .map_err(|e| format!("CreateOrCondition: {e}"))?,
            });
        }
        let badge_condition = cond.ok_or_else(|| "empty badge list".to_string())?;
        let walker = unsafe { uia.ControlViewWalker() }
            .map_err(|e| format!("ControlViewWalker: {e}"))?;
        Ok(Self {
            uia,
            badge_condition,
            toolbar_condition,
            edit_condition,
            walker,
            cache: HashMap::new(),
            sites: HashMap::new(),
            last_check_ms: 0.0,
            short_cache: false,
        })
    }

    pub fn last_check_ms(&self) -> f64 {
        self.last_check_ms
    }

    pub fn check(&mut self, hwnd: isize) -> BadgeResult {
        let now = tick_count64();
        let title = Self::title_hash(&get_window_text(hwnd));
        if let Some(&(res, at, seen)) = self.cache.get(&hwnd)
            && Self::cached_still_good(res, now.saturating_sub(at), seen == title)
        {
            return res;
        }
        let t0 = Instant::now();
        self.short_cache = false;
        let r = self.probe(hwnd);
        self.last_check_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if self.cache.len() > 256 {
            self.cache.clear();
        }
        let stamp = if self.short_cache && r == BadgeResult::NoBadge {
            now - (Self::NO_BADGE_TTL_MS - 5_000)
        } else {
            now
        };
        self.cache.insert(hwnd, (r, stamp, title));
        r
    }

    /// How long a "not private" answer is kept for one window (was 30 s).
    pub const NO_BADGE_TTL_MS: i64 = 10_000;

    /// 0.4.4 hotfix2: whether a cached answer for a window still holds. A private window stays
    /// private; any other answer is checked again once the window title changes (a new page or
    /// tab), and after its time runs out.
    pub fn cached_still_good(res: BadgeResult, age_ms: i64, same_title: bool) -> bool {
        match res {
            BadgeResult::Private => age_ms < 600_000,
            BadgeResult::CheckFailed => same_title && age_ms < 5_000,
            _ => same_title && age_ms < Self::NO_BADGE_TTL_MS,
        }
    }

    fn title_hash(title: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        title.hash(&mut h);
        h.finish()
    }

    /// 0.4.4 hotfix2: a profile-button name that says the window is private, in any position
    /// ("You're Private", "Incognito (2)", "Ẩn danh").
    pub fn avatar_name_is_private(name: &str) -> bool {
        let n = normalize(name).to_lowercase();
        Self::PRIVATE_WORDS.iter().any(|w| n.contains(w))
    }

    /// True when `el` lies inside web page content (a Document), where a link or heading may be
    /// named "Private" without the window being private.
    fn inside_document(&self, el: &IUIAutomationElement) -> bool {
        let mut cur = el.clone();
        for _ in 0..64 {
            let Ok(parent) = (unsafe { self.walker.GetParentElement(&cur) }) else {
                return false;
            };
            if unsafe { parent.CurrentControlType() }.is_ok_and(|t| t == UIA_DocumentControlTypeId)
            {
                return true;
            }
            cur = parent;
        }
        false
    }

    fn probe(&mut self, hwnd: isize) -> BadgeResult {
        let root = match unsafe { self.uia.ElementFromHandle(HWND(hwnd as *mut c_void)) } {
            Ok(el) => el,
            Err(e) => {
                AgentLog::debug(&format!("uia badge check failed: {e}"));
                return BadgeResult::CheckFailed;
            }
        };
        let root_name = element_name(&root);
        if Self::root_name_is_private(Some(&root_name)) {
            return BadgeResult::Private;
        }
        match unsafe { root.FindFirst(TreeScope_Descendants, &self.toolbar_condition) } {
            Ok(_) => {}
            // windows-rs maps a null result (S_OK, nothing found) to an error whose code is S_OK.
            Err(e) if e.code().is_ok() => {
                self.short_cache = true;
                return Self::no_toolbar_result(Some(&root_name));
            }
            Err(e) => {
                AgentLog::debug(&format!("uia toolbar search failed: {e}"));
                return Self::search_error_result(false, BadgeResult::NoBadge);
            }
        }
        // 0.4.4 hotfix2: the whole window, not only its first toolbar (the badge may sit in the
        // title bar or a second toolbar), and the profile button by class as well as by name.
        let hits = match unsafe { root.FindAll(TreeScope_Descendants, &self.badge_condition) } {
            Ok(h) => h,
            Err(e) => {
                let not_found = e.code().is_ok();
                if !not_found {
                    AgentLog::debug(&format!("uia badge search failed: {e}"));
                }
                return Self::search_error_result(not_found, BadgeResult::NoBadge);
            }
        };
        let n = unsafe { hits.Length() }.unwrap_or(0);
        for i in 0..n {
            let Ok(el) = (unsafe { hits.GetElement(i) }) else {
                return BadgeResult::CheckFailed;
            };
            let class = unsafe { el.CurrentClassName() }
                .map(|b| b.to_string())
                .unwrap_or_default();
            let name = element_name(&el);
            if Self::AVATAR_CLASSES.contains(&class.as_str()) {
                if Self::avatar_name_is_private(&name) {
                    return BadgeResult::Private;
                }
            } else if !self.inside_document(&el) {
                return BadgeResult::Private;
            }
        }
        BadgeResult::NoBadge
    }

    /// A8: a UI Automation search that found nothing gives `if_not_found`; a search that
    /// failed (timeout, COM error) fails closed as `CheckFailed`, never `NoBadge`.
    pub fn search_error_result(not_found: bool, if_not_found: BadgeResult) -> BadgeResult {
        if not_found { if_not_found } else { BadgeResult::CheckFailed }
    }

    /// A window with no toolbar (fullscreen, kiosk, web app, DevTools, PiP, or initialising):
    /// readable name without private tag is `NoBadge`; empty/unreadable name fails closed.
    pub fn no_toolbar_result(root_name: Option<&str>) -> BadgeResult {
        if Self::root_name_is_private(root_name) {
            BadgeResult::Private
        } else if root_name.is_none_or(|s| s.trim().is_empty()) {
            BadgeResult::CheckFailed
        } else {
            BadgeResult::NoBadge
        }
    }

    /// True when a browser window's root name (its title) marks a private window: a private-mode
    /// tag in `(...)` or `[...]` at the end ("... - Google Chrome (Incognito)"), or a tag between
    /// the page title and the browser name ("... - [InPrivate] - Microsoft Edge", 0.4.4 hotfix2),
    /// or a last part that says "Private Browsing" (Firefox). Zero-width characters (Edge puts
    /// one between "Microsoft" and "Edge") and long dashes are ignored.
    pub fn root_name_is_private(name: Option<&str>) -> bool {
        let Some(name) = name else { return false };
        let n = normalize(name);
        let n = n.trim_end();
        if Self::trailing_tag_is_private(n) {
            return true;
        }
        let parts: Vec<&str> = n.split(" - ").collect();
        if parts.len() < 2 {
            return false;
        }
        if parts[parts.len() - 1]
            .to_lowercase()
            .contains("private browsing")
        {
            return true;
        }
        parts[1..].iter().any(|seg| {
            let tag = seg
                .trim()
                .trim_start_matches(['(', '['])
                .trim_end_matches([')', ']'])
                .trim();
            Self::BADGE_NAMES.iter().any(|b| b.eq_ignore_ascii_case(tag))
        })
    }

    fn trailing_tag_is_private(n: &str) -> bool {
        let mut chars = n.chars();
        let Some(last) = chars.next_back() else {
            return false;
        };
        if n.len() < 3 || (last != ')' && last != ']') {
            return false;
        }
        let open_ch = if last == ')' { '(' } else { '[' };
        let Some(open) = n.rfind(open_ch) else {
            return false;
        };
        let tag = n[open + 1..n.len() - 1].trim();
        Self::BADGE_NAMES
            .iter()
            .any(|b| b.eq_ignore_ascii_case(tag))
    }

    /// Host in the address bar of a Chromium window, cached for 1.5 s per window.
    pub fn read_site(&mut self, hwnd: isize) -> String {
        let now = tick_count64();
        if let Some((site, at)) = self.sites.get(&hwnd)
            && now.saturating_sub(*at) < 1500
        {
            return site.clone();
        }
        let site = self.probe_site(hwnd);
        if self.sites.len() > 256 {
            self.sites.clear();
        }
        self.sites.insert(hwnd, (site.clone(), now));
        site
    }

    fn probe_site(&self, hwnd: isize) -> String {
        let Ok(root) = (unsafe { self.uia.ElementFromHandle(HWND(hwnd as *mut c_void)) }) else {
            return String::new();
        };
        let Ok(toolbar) = (unsafe { root.FindFirst(TreeScope_Descendants, &self.toolbar_condition) })
        else {
            return String::new();
        };
        let Ok(edit) = (unsafe { toolbar.FindFirst(TreeScope_Descendants, &self.edit_condition) })
        else {
            return String::new();
        };
        let Ok(val) = (unsafe { edit.GetCurrentPropertyValue(UIA_ValueValuePropertyId) }) else {
            return String::new();
        };
        let s = variant_to_string(&val);
        GuardrailPolicy::site_from_address(Some(&s))
    }
}

/// Drops zero-width characters and turns en and em dashes into `-`.
fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}'))
        .map(|c| if c == '\u{2013}' || c == '\u{2014}' { '-' } else { c })
        .collect()
}

fn element_name(element: &IUIAutomationElement) -> String {
    match unsafe { element.GetCurrentPropertyValue(UIA_NamePropertyId) } {
        Ok(v) => variant_to_string(&v),
        Err(_) => String::new(),
    }
}

fn variant_to_string(v: &VARIANT) -> String {
    unsafe {
        if v.Anonymous.Anonymous.vt != VT_BSTR {
            return String::new();
        }
        v.Anonymous.Anonymous.Anonymous.bstrVal.to_string()
    }
}
