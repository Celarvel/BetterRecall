// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! UI Automation lookup of Chromium private-mode badges and address-bar site (`BrowserBadgeDetector.cs`).

use std::collections::HashMap;
use std::ffi::c_void;
use std::time::Instant;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR};
use windows::Win32::UI::WindowsAndMessaging::{GW_OWNER, GetWindow};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_Full, CUIAutomation, IUIAutomation, IUIAutomationCacheRequest,
    IUIAutomationCondition, IUIAutomationElement, TreeScope_Children, TreeScope_Descendants,
    TreeScope_Element, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_NamePropertyId, UIA_TabItemControlTypeId,
    UIA_ToolBarControlTypeId, UIA_ValueValuePropertyId,
};

use crate::guardrails::policy::{BadgeResult, GuardrailPolicy};
use crate::native::{get_window_text, tick_count64};
use crate::util::AgentLog;

/// Must be created and used on a COM-initialised (MTA) thread.
pub struct BrowserBadgeDetector {
    uia: IUIAutomation,
    edit_condition: IUIAutomationCondition,
    true_condition: IUIAutomationCondition,
    /// Name, class and control type of each child, fetched in one call per container.
    cache_request: IUIAutomationCacheRequest,
    /// Per window: result, when it was found, and a hash of the window title then.
    cache: HashMap<isize, (BadgeResult, i64, u64)>,
    /// Per window: a title hash not yet checked and when it was first seen (0.4.5 settle).
    title_seen: HashMap<isize, (u64, i64)>,
    /// Per window: its first toolbar (address bar host), found by the badge walk.
    toolbars: HashMap<isize, IUIAutomationElement>,
    sites: HashMap<isize, (String, i64)>,
    last_check_ms: f64,
    short_cache: bool,
    /// 0.4.5 part 2: the last probe saw a Brave window without its profile button yet.
    recheck_soon: bool,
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
        let edit_condition = unsafe {
            uia.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_EditControlTypeId.0),
            )
        }
        .map_err(|e| format!("CreatePropertyCondition edit: {e}"))?;

        let true_condition =
            unsafe { uia.CreateTrueCondition() }.map_err(|e| format!("CreateTrueCondition: {e}"))?;
        let cache_request = unsafe { uia.CreateCacheRequest() }
            .map_err(|e| format!("CreateCacheRequest: {e}"))?;
        unsafe {
            for prop in [
                UIA_NamePropertyId,
                UIA_ClassNamePropertyId,
                UIA_ControlTypePropertyId,
            ] {
                cache_request
                    .AddProperty(prop)
                    .map_err(|e| format!("AddProperty: {e}"))?;
            }
            cache_request
                .SetTreeScope(TreeScope_Element)
                .map_err(|e| format!("SetTreeScope: {e}"))?;
            // 0.4.5 part 2: walk the raw view. The control view (the default) leaves out parts
            // of Brave's toolbar, the profile button among them, so the walk found a private
            // window's "You're Private" button only in some layouts.
            let raw = uia
                .RawViewCondition()
                .map_err(|e| format!("RawViewCondition: {e}"))?;
            cache_request
                .SetTreeFilter(&raw)
                .map_err(|e| format!("SetTreeFilter: {e}"))?;
            cache_request
                .SetAutomationElementMode(AutomationElementMode_Full)
                .map_err(|e| format!("SetAutomationElementMode: {e}"))?;
        }
        Ok(Self {
            uia,
            edit_condition,
            true_condition,
            cache_request,
            cache: HashMap::new(),
            title_seen: HashMap::new(),
            toolbars: HashMap::new(),
            sites: HashMap::new(),
            last_check_ms: 0.0,
            short_cache: false,
            recheck_soon: false,
        })
    }

    pub fn last_check_ms(&self) -> f64 {
        self.last_check_ms
    }

    /// Whether an owner window's badge result hides a pop-up owned by it: `Private`, `CheckFailed`
    /// and `NotChecked` all fail closed so a pop-up is never left unmasked while its owner is hidden.
    pub fn owner_hides_popup(owner: BadgeResult) -> Option<BadgeResult> {
        crate::guardrails::policy::GuardrailPolicy::badge_hides(owner).then_some(owner)
    }

    pub fn check(&mut self, hwnd: isize) -> BadgeResult {
        // 0.4.5 part 2: a browser pop-up (Translate, permission, download bubbles) is its own
        // top-level window with no profile button; it takes its owner window's answer when
        // that one hides (private or check failed/skipped — fail closed).
        let owner = unsafe { GetWindow(HWND(hwnd as *mut c_void), GW_OWNER) }
            .map(|h| h.0 as isize)
            .unwrap_or(0);
        if owner != 0 && owner != hwnd {
            let owner_res = self.check_one(owner);
            if let Some(res) = Self::owner_hides_popup(owner_res) {
                return res;
            }
        }
        self.check_one(hwnd)
    }

    fn check_one(&mut self, hwnd: isize) -> BadgeResult {
        let now = tick_count64();
        let title = Self::title_hash(&get_window_text(hwnd));
        if let Some(&(res, at, seen)) = self.cache.get(&hwnd) {
            if Self::cached_still_good(res, now.saturating_sub(at), seen == title) {
                self.title_seen.remove(&hwnd);
                return res;
            }
            // 0.4.5: a tab opening or closing changes the title while the browser rebuilds its
            // tree; checking then stalls it. A not-private answer holds until the new title has
            // stayed for TITLE_SETTLE_MS (a window does not turn private by changing tabs).
            if seen != title {
                let since = match self.title_seen.get(&hwnd) {
                    Some(&(h, t)) if h == title => t,
                    _ => {
                        self.title_seen.insert(hwnd, (title, now));
                        now
                    }
                };
                if Self::title_settling(res, now.saturating_sub(since)) {
                    return res;
                }
            }
        }
        self.title_seen.remove(&hwnd);
        let t0 = Instant::now();
        self.short_cache = false;
        self.recheck_soon = false;
        let r = self.probe(hwnd);
        self.last_check_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if self.cache.len() > 256 {
            self.cache.clear();
            self.title_seen.clear();
            self.toolbars.clear();
        }
        let stamp = if self.short_cache && r == BadgeResult::NoBadge {
            now - (Self::NO_BADGE_TTL_MS - 5_000)
        } else if self.recheck_soon {
            // A failed check is kept 5 s; this one is checked again after 1 s.
            now - 4_000
        } else {
            now
        };
        self.cache.insert(hwnd, (r, stamp, title));
        r
    }

    /// How long a "not private" answer is kept for one window (was 30 s).
    pub const NO_BADGE_TTL_MS: i64 = 10_000;

    /// 0.4.5: how long a new window title must stay before a not-private window is checked again.
    pub const TITLE_SETTLE_MS: i64 = 1_000;

    /// 0.4.5: the walk of the browser's own controls stops after this many elements.
    pub const MAX_WALK_ELEMENTS: usize = 600;

    /// 0.4.5: whether a cached answer still holds while a changed title settles. Only a
    /// not-private answer waits; a failed check or no answer is checked at once.
    pub fn title_settling(res: BadgeResult, ms_since_title_change: i64) -> bool {
        res == BadgeResult::NoBadge && ms_since_title_change < Self::TITLE_SETTLE_MS
    }

    /// 0.4.5 part 2: Brave builds a new window's toolbar before its profile button, the only
    /// thing that tells a private window apart; a walk in between found no marker. A Brave
    /// window (any `Brave*` class seen) with neither the button nor a web-app frame counts as
    /// not checked yet.
    pub fn brave_avatar_missing(saw_brave: bool, saw_avatar: bool, saw_web_app: bool) -> bool {
        saw_brave && !saw_avatar && !saw_web_app
    }

    /// 0.4.5: whether a walked element's children are skipped: web page content (a Document)
    /// and the window that hosts it, and (part 2) each tab's insides, so many tabs do not use
    /// up [`Self::MAX_WALK_ELEMENTS`] before the profile button. Searching them made the browser build its whole page tree.
    pub fn prune_subtree(control_type: i32, class: &str) -> bool {
        control_type == UIA_DocumentControlTypeId.0
            || control_type == UIA_TabItemControlTypeId.0
            || class == "Chrome_RenderWidgetHostHWND"
    }

    /// 0.4.5: whether a walked element outside web content marks a private window.
    pub fn element_marks_private(class: &str, name: &str) -> bool {
        if Self::AVATAR_CLASSES.contains(&class) {
            Self::avatar_name_is_private(name)
        } else {
            Self::BADGE_NAMES.contains(&name)
        }
    }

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

    /// 0.4.5: walks the browser's own controls (title bar, tab strip, toolbars, profile button)
    /// depth first, one cached-children call per container, never entering web content.
    /// Returns whether a toolbar was seen and whether a private marker was found; the first
    /// toolbar is kept for [`Self::read_site`]. `Err` when a call failed.
    fn walk_chrome(&mut self, hwnd: isize, root: &IUIAutomationElement) -> Result<(bool, bool), ()> {
        let mut stack: Vec<IUIAutomationElement> = vec![root.clone()];
        let mut seen = 0usize;
        let mut toolbar: Option<IUIAutomationElement> = None;
        let (mut saw_brave, mut saw_avatar, mut saw_web_app) = (false, false, false);
        while let Some(node) = stack.pop() {
            let kids = match unsafe {
                node.FindAllBuildCache(TreeScope_Children, &self.true_condition, &self.cache_request)
            } {
                Ok(k) => k,
                // A null array (nothing found) comes back as an error whose code is S_OK.
                Err(e) if e.code().is_ok() => continue,
                Err(e) => {
                    AgentLog::debug(&format!("uia badge walk failed: {e}"));
                    return Err(());
                }
            };
            let n = unsafe { kids.Length() }.unwrap_or(0);
            let mut next = Vec::new();
            for i in 0..n {
                let Ok(el) = (unsafe { kids.GetElement(i) }) else {
                    return Err(());
                };
                seen += 1;
                let class = unsafe { el.CachedClassName() }
                    .map(|b| b.to_string())
                    .unwrap_or_default();
                let name = cached_name(&el);
                let control = unsafe { el.CachedControlType() }.map(|t| t.0).unwrap_or(0);
                if Self::element_marks_private(&class, &name) {
                    return Ok((true, true));
                }
                saw_brave |= class.starts_with("Brave");
                saw_avatar |= Self::AVATAR_CLASSES.contains(&class.as_str());
                saw_web_app |= class.starts_with("WebApp");
                if control == UIA_ToolBarControlTypeId.0 && toolbar.is_none() {
                    toolbar = Some(el.clone());
                }
                if !Self::prune_subtree(control, &class) {
                    next.push(el);
                }
            }
            if seen >= Self::MAX_WALK_ELEMENTS {
                break;
            }
            // Depth first in document order, like the FindFirst it replaces.
            stack.extend(next.into_iter().rev());
        }
        self.recheck_soon = Self::brave_avatar_missing(saw_brave, saw_avatar, saw_web_app);
        let has_toolbar = toolbar.is_some();
        match toolbar {
            Some(t) => {
                self.toolbars.insert(hwnd, t);
            }
            None => {
                self.toolbars.remove(&hwnd);
            }
        }
        Ok((has_toolbar, false))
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
        // 0.4.4 hotfix2 searched the whole window, web page included, with FindAll; Chromium
        // answers on its UI thread and builds the page's accessibility tree for it, which made
        // tab opening and closing stutter. 0.4.5 walks only the browser's own controls.
        match self.walk_chrome(hwnd, &root) {
            Err(()) => BadgeResult::CheckFailed,
            Ok((_, true)) => BadgeResult::Private,
            Ok((false, false)) => {
                self.short_cache = true;
                Self::no_toolbar_result(Some(&root_name))
            }
            Ok((true, false)) if self.recheck_soon => BadgeResult::CheckFailed,
            Ok((true, false)) => BadgeResult::NoBadge,
        }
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

    fn probe_site(&mut self, hwnd: isize) -> String {
        if let Some(site) = self
            .toolbars
            .get(&hwnd)
            .and_then(|t| self.site_in_toolbar(t))
        {
            return site;
        }
        let Ok(root) = (unsafe { self.uia.ElementFromHandle(HWND(hwnd as *mut c_void)) }) else {
            return String::new();
        };
        if self.walk_chrome(hwnd, &root).is_err() {
            return String::new();
        }
        self.toolbars
            .get(&hwnd)
            .and_then(|t| self.site_in_toolbar(t))
            .unwrap_or_default()
    }

    /// Host in the address bar inside `toolbar`; `None` when the toolbar is gone.
    fn site_in_toolbar(&self, toolbar: &IUIAutomationElement) -> Option<String> {
        let edit = unsafe { toolbar.FindFirst(TreeScope_Descendants, &self.edit_condition) }.ok()?;
        let val = unsafe { edit.GetCurrentPropertyValue(UIA_ValueValuePropertyId) }.ok()?;
        let s = variant_to_string(&val);
        Some(GuardrailPolicy::site_from_address(Some(&s)))
    }
}

/// Drops zero-width characters and turns en and em dashes into `-`.
fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}'))
        .map(|c| if c == '\u{2013}' || c == '\u{2014}' { '-' } else { c })
        .collect()
}

fn cached_name(element: &IUIAutomationElement) -> String {
    match unsafe { element.GetCachedPropertyValue(UIA_NamePropertyId) } {
        Ok(v) => variant_to_string(&v),
        Err(_) => String::new(),
    }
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
