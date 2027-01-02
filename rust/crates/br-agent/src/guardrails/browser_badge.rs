// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! UI Automation lookup of Chromium private-mode badges and address-bar site (`BrowserBadgeDetector.cs`).

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::time::Instant;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Variant::{VARIANT, VT_BSTR};
use windows::Win32::UI::WindowsAndMessaging::{GW_OWNER, GetWindow};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_Full, IUIAutomation, IUIAutomationCacheRequest,
    IUIAutomationCondition, IUIAutomationElement, TreeScope_Children, TreeScope_Descendants,
    TreeScope_Element, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_NamePropertyId, UIA_TabItemControlTypeId,
    UIA_ToolBarControlTypeId, UIA_ValueValuePropertyId,
};

use crate::guardrails::policy::{BadgeResult, GuardrailPolicy};
use crate::guardrails::ui_automation::{SLOW_MS, client, is_hung, timed};
use crate::guardrails::window_inspector::WindowInspector;
use crate::native::{get_window_text, tick_count64};
use crate::util::AgentLog;

pub struct BrowserBadgeDetector {
    uia: IUIAutomation,
    edit_condition: IUIAutomationCondition,
    true_condition: IUIAutomationCondition,
    cache_request: IUIAutomationCacheRequest,
    cache: HashMap<isize, (BadgeResult, i64, u64)>,
    title_seen: HashMap<isize, (u64, i64)>,
    toolbars: HashMap<isize, IUIAutomationElement>,
    bare: HashSet<isize>,
    sites: HashMap<isize, (String, i64)>,
    last_check_ms: f64,
    short_cache: bool,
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

    pub const AVATAR_CLASSES: &'static [&'static str] =
        &["AvatarToolbarButton", "BraveAvatarToolbarButton"];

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
        "无痕",
        "シークレット",
        "시크릿",
        "инкогнито",
        "інкогніто",
        "анонімн",
        "приват",
        "gizli",
        "inkognit",
        "incògnit",
        "anônim",
        "anónim",
        "anonymn",
        "ανώνυμ",
        "בסתר",
        "متخف",
        "ไม่ระบุตัวตน",
        "samaran",
    ];

    const TITLE_TAGS: &'static [&'static str] = &[
        "incógnito",
        "ẩn danh",
        "инкогнито",
        "режим инкогнито",
        "інкогніто",
        "режим інкогніто",
        "gizli",
        "gizli mod",
        "anônima",
        "navegação anônima",
        "navegação anónima",
        "navigation privée",
        "navigazione in incognito",
        "anonymní",
        "anonymní režim",
        "inkognitó",
        "无痕",
        "无痕模式",
        "無痕",
        "無痕模式",
        "隐身模式",
        "シークレット モード",
        "시크릿 모드",
    ];

    pub fn new() -> Result<Self, String> {
        let uia = client()?;
        // SAFETY: `uia` is a live IUIAutomation on this MTA thread and the VARIANT holds a plain VT_I4 value.
        let edit_condition = unsafe {
            uia.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_EditControlTypeId.0),
            )
        }
        .map_err(|e| format!("CreatePropertyCondition edit: {e}"))?;

        // SAFETY: `uia` is a live IUIAutomation on this MTA thread.
        let true_condition =
            unsafe { uia.CreateTrueCondition() }.map_err(|e| format!("CreateTrueCondition: {e}"))?;
        // SAFETY: `uia` is a live IUIAutomation on this MTA thread.
        let cache_request = unsafe { uia.CreateCacheRequest() }
            .map_err(|e| format!("CreateCacheRequest: {e}"))?;
        // SAFETY: `cache_request` and `uia` are live UIA COM interfaces owned by this MTA thread.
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
            bare: HashSet::new(),
            sites: HashMap::new(),
            last_check_ms: 0.0,
            short_cache: false,
            recheck_soon: false,
        })
    }

    pub fn last_check_ms(&self) -> f64 {
        self.last_check_ms
    }

    pub fn owner_hides_popup(owner: BadgeResult) -> Option<BadgeResult> {
        crate::guardrails::policy::GuardrailPolicy::badge_hides(owner).then_some(owner)
    }

    pub fn check(&mut self, hwnd: isize) -> BadgeResult {
        // SAFETY: GetWindow validates the HWND internally and returns an error/null for invalid handles.
        let owner = unsafe { GetWindow(HWND(hwnd as *mut c_void), GW_OWNER) }
            .map(|h| h.0 as isize)
            .unwrap_or(0);
        // PRIVACY: if a popup's owner browser window is private or fails the badge check, fail closed and hide the popup too.
        if owner != 0 && owner != hwnd {
            let owner_res = self.check_one(owner);
            if let Some(res) = Self::owner_hides_popup(owner_res) {
                return res;
            }
        }
        let res = self.check_one(hwnd);
        // PRIVACY: picture-in-picture and undocked DevTools have no toolbar to read, so they count as private while the same browser process has a private window open.
        if res == BadgeResult::NoBadge && self.bare.contains(&hwnd) {
            let title = get_window_text(hwnd);
            if WindowInspector::sibling_windows(hwnd).into_iter().any(|h| {
                self.check_one(h) == BadgeResult::Private
                    && !Self::same_browser_name(&title, &get_window_text(h))
            }) {
                return BadgeResult::Private;
            }
        }
        res
    }

    pub fn same_browser_name(title: &str, private_title: &str) -> bool {
        let name = title_tail(title);
        !name.is_empty() && title_tail(private_title).starts_with(&name)
    }

    fn check_one(&mut self, hwnd: isize) -> BadgeResult {
        let now = tick_count64();
        let title = Self::title_hash(&get_window_text(hwnd));
        if let Some(&(res, at, seen)) = self.cache.get(&hwnd) {
            if Self::cached_still_good(res, now.saturating_sub(at), seen == title) {
                self.title_seen.remove(&hwnd);
                return res;
            }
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
            self.bare.clear();
        }
        let stamp = if self.short_cache && r == BadgeResult::NoBadge {
            now - (Self::NO_BADGE_TTL_MS - 5_000)
        } else if self.recheck_soon {
            now - 4_000
        } else {
            now
        };
        self.cache.insert(hwnd, (r, stamp, title));
        r
    }

    pub const NO_BADGE_TTL_MS: i64 = 10_000;

    pub const TITLE_SETTLE_MS: i64 = 1_000;

    pub const MAX_WALK_ELEMENTS: usize = 600;

    pub fn title_settling(res: BadgeResult, ms_since_title_change: i64) -> bool {
        res == BadgeResult::NoBadge && ms_since_title_change < Self::TITLE_SETTLE_MS
    }

    pub fn brave_avatar_missing(saw_brave: bool, saw_avatar: bool, saw_web_app: bool) -> bool {
        saw_brave && !saw_avatar && !saw_web_app
    }

    pub fn prune_subtree(control_type: i32, class: &str) -> bool {
        control_type == UIA_DocumentControlTypeId.0
            || control_type == UIA_TabItemControlTypeId.0
            || class == "Chrome_RenderWidgetHostHWND"
    }

    pub fn element_marks_private(class: &str, name: &str) -> bool {
        if Self::AVATAR_CLASSES.contains(&class) {
            Self::avatar_name_is_private(name)
        } else {
            Self::BADGE_NAMES.contains(&name)
        }
    }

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

    pub fn avatar_name_is_private(name: &str) -> bool {
        let n = normalize(name).to_lowercase();
        Self::PRIVATE_WORDS.iter().any(|w| n.contains(w))
    }

    fn walk_chrome(&mut self, hwnd: isize, root: &IUIAutomationElement) -> Result<(bool, bool), ()> {
        let mut stack: Vec<IUIAutomationElement> = vec![root.clone()];
        let mut seen = 0usize;
        let mut toolbar: Option<IUIAutomationElement> = None;
        let (mut saw_brave, mut saw_avatar, mut saw_web_app) = (false, false, false);
        let mut any_web_app = false;
        while let Some(node) = stack.pop() {
            // SAFETY: `node`, `self.true_condition`, and `self.cache_request` are live UIA COM objects on this MTA thread.
            let kids = match unsafe {
                node.FindAllBuildCache(TreeScope_Children, &self.true_condition, &self.cache_request)
            } {
                Ok(k) => k,
                Err(e) if e.code().is_ok() => continue,
                Err(e) => {
                    AgentLog::debug(&format!("uia badge walk failed: {e}"));
                    return Err(());
                }
            };
            // SAFETY: `kids` is a valid IUIAutomationElementArray returned by FindAllBuildCache.
            let n = unsafe { kids.Length() }.unwrap_or(0);
            let mut next = Vec::new();
            for i in 0..n {
                // SAFETY: `i < n` is within `kids`'s reported length.
                let Ok(el) = (unsafe { kids.GetElement(i) }) else {
                    return Err(());
                };
                seen += 1;
                // SAFETY: `el` was built with `cache_request` including `UIA_ClassNamePropertyId`.
                let class = unsafe { el.CachedClassName() }
                    .map(|b| b.to_string())
                    .unwrap_or_default();
                let name = cached_name(&el);
                // SAFETY: `el` was built with `cache_request` including `UIA_ControlTypePropertyId`.
                let control = unsafe { el.CachedControlType() }.map(|t| t.0).unwrap_or(0);
                if Self::element_marks_private(&class, &name) {
                    return Ok((true, true));
                }
                saw_brave |= class.starts_with("Brave");
                saw_avatar |= Self::AVATAR_CLASSES.contains(&class.as_str());
                saw_web_app |= class.starts_with("WebApp");
                any_web_app |= class.contains("WebApp");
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
            stack.extend(next.into_iter().rev());
        }
        self.recheck_soon = Self::brave_avatar_missing(saw_brave, saw_avatar, saw_web_app);
        let has_toolbar = toolbar.is_some();
        if has_toolbar || any_web_app {
            self.bare.remove(&hwnd);
        } else {
            self.bare.insert(hwnd);
        }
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
        // PRIVACY: fail closed as CheckFailed while the browser does not respond.
        if is_hung(hwnd) {
            return BadgeResult::CheckFailed;
        }
        // SAFETY: `self.uia` is a live IUIAutomation on this MTA thread and ElementFromHandle validates the HWND.
        let (root, _) = timed("private browsing", "opening the window", || unsafe {
            self.uia.ElementFromHandle(HWND(hwnd as *mut c_void))
        });
        let root = match root {
            Ok(el) => el,
            Err(e) => {
                AgentLog::debug(&format!("uia badge check failed: {e}"));
                // PRIVACY: fail closed as CheckFailed when UIA cannot inspect a browser window.
                return BadgeResult::CheckFailed;
            }
        };
        let root_name = element_name(&root);
        if Self::root_name_is_private(Some(&root_name)) {
            return BadgeResult::Private;
        }
        // PRIVACY: fail closed as CheckFailed when the chrome walk fails or Brave's avatar button is missing.
        match self.walk_timed(hwnd, &root) {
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

    pub fn search_error_result(not_found: bool, if_not_found: BadgeResult) -> BadgeResult {
        if not_found { if_not_found } else { BadgeResult::CheckFailed }
    }

    pub fn no_toolbar_result(root_name: Option<&str>) -> BadgeResult {
        if Self::root_name_is_private(root_name) {
            BadgeResult::Private
        } else if root_name.is_none_or(|s| s.trim().is_empty()) {
            BadgeResult::CheckFailed
        } else {
            BadgeResult::NoBadge
        }
    }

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
            || Self::TITLE_TAGS.contains(&tag.to_lowercase().as_str())
    }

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

    fn walk_timed(&mut self, hwnd: isize, root: &IUIAutomationElement) -> Result<(bool, bool), ()> {
        let t0 = Instant::now();
        let r = self.walk_chrome(hwnd, root);
        let ms = t0.elapsed().as_millis();
        if ms >= SLOW_MS {
            AgentLog::info(&format!("slow window check: private browsing, reading the toolbar took {ms} ms"));
        }
        r
    }

    fn probe_site(&mut self, hwnd: isize) -> String {
        if is_hung(hwnd) {
            return String::new();
        }
        if let Some(site) = self
            .toolbars
            .get(&hwnd)
            .and_then(|t| self.site_in_toolbar(t))
        {
            return site;
        }
        // SAFETY: `self.uia` is a live IUIAutomation on this MTA thread and ElementFromHandle validates the HWND.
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

    fn site_in_toolbar(&self, toolbar: &IUIAutomationElement) -> Option<String> {
        // SAFETY: `toolbar` and `self.edit_condition` are live UIA COM objects on this MTA thread.
        let edit = unsafe { toolbar.FindFirst(TreeScope_Descendants, &self.edit_condition) }.ok()?;
        // SAFETY: `edit` is a live IUIAutomationElement returned by FindFirst.
        let val = unsafe { edit.GetCurrentPropertyValue(UIA_ValueValuePropertyId) }.ok()?;
        let s = variant_to_string(&val);
        Some(GuardrailPolicy::site_from_address(Some(&s)))
    }
}

pub(crate) fn title_tail(title: &str) -> String {
    let t = normalize(title).to_lowercase();
    t.rsplit(" - ").next().unwrap_or("").trim().to_string()
}

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}'))
        .map(|c| if c == '\u{2013}' || c == '\u{2014}' { '-' } else { c })
        .collect()
}

fn cached_name(element: &IUIAutomationElement) -> String {
    // SAFETY: `element` was retrieved with `cache_request` caching `UIA_NamePropertyId`.
    match unsafe { element.GetCachedPropertyValue(UIA_NamePropertyId) } {
        Ok(v) => variant_to_string(&v),
        Err(_) => String::new(),
    }
}

fn element_name(element: &IUIAutomationElement) -> String {
    // SAFETY: `element` is a live IUIAutomationElement on this MTA thread.
    match unsafe { element.GetCurrentPropertyValue(UIA_NamePropertyId) } {
        Ok(v) => variant_to_string(&v),
        Err(_) => String::new(),
    }
}

fn variant_to_string(v: &VARIANT) -> String {
    // SAFETY: `v` is a valid VARIANT and `bstrVal` is read only after verifying `vt == VT_BSTR`.
    unsafe {
        if v.Anonymous.Anonymous.vt != VT_BSTR {
            return String::new();
        }
        v.Anonymous.Anonymous.Anonymous.bstrVal.to_string()
    }
}
