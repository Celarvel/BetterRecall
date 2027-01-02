// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Pure guardrail policy decisions (`GuardrailPolicy.cs`).

use std::path::Path;

use br_contracts::{PrivacySettings, full_path};

use crate::guardrails::browser_badge::title_tail;
use crate::guardrails::window_inspector::WindowInspector;
use crate::native::get_window_text;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub exe_path: String,
    pub title: String,
    pub class_name: String,
}

impl WindowInfo {
    pub fn process_name(&self) -> &str {
        file_name(&self.exe_path)
    }
}

fn file_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
}

fn has_folder(path: &str) -> bool {
    path.contains(['\\', '/'])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeResult {
    NotChecked,
    NotBrowser,
    NoBadge,
    Private,
    CheckFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardReason {
    None,
    SessionLocked,
    KeyLocked,
    NoForeground,
    DenyProcess,
    DenyPath,
    DenyTitle,
    DisplayAffinity,
    PrivateBadge,
    BadgeCheckFailed,
    ForegroundChanged,
    NotResponding,
}

impl GuardReason {
    pub const COUNT: usize = 12;
    pub const ALL: [Self; Self::COUNT] = [
        Self::None,
        Self::SessionLocked,
        Self::KeyLocked,
        Self::NoForeground,
        Self::DenyProcess,
        Self::DenyPath,
        Self::DenyTitle,
        Self::DisplayAffinity,
        Self::PrivateBadge,
        Self::BadgeCheckFailed,
        Self::ForegroundChanged,
        Self::NotResponding,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::None => 0,
            Self::SessionLocked => 1,
            Self::KeyLocked => 2,
            Self::NoForeground => 3,
            Self::DenyProcess => 4,
            Self::DenyPath => 5,
            Self::DenyTitle => 6,
            Self::DisplayAffinity => 7,
            Self::PrivateBadge => 8,
            Self::BadgeCheckFailed => 9,
            Self::ForegroundChanged => 10,
            Self::NotResponding => 11,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::SessionLocked => "session-locked",
            Self::KeyLocked => "key-locked",
            Self::NoForeground => "no-foreground",
            Self::DenyProcess => "deny-process",
            Self::DenyPath => "deny-path",
            Self::DenyTitle => "deny-title",
            Self::DisplayAffinity => "display-affinity",
            Self::PrivateBadge => "private-badge",
            Self::BadgeCheckFailed => "badge-check-failed",
            Self::ForegroundChanged => "foreground-changed",
            Self::NotResponding => "not-responding",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuardDecision {
    pub allow: bool,
    pub reason: GuardReason,
}

impl GuardDecision {
    pub const ALLOWED: Self = Self {
        allow: true,
        reason: GuardReason::None,
    };

    pub const fn deny(reason: GuardReason) -> Self {
        Self {
            allow: false,
            reason,
        }
    }
}

pub struct GuardrailPolicy;

impl GuardrailPolicy {
    const BROWSERS: &'static [&'static str] = &[
        "chrome.exe",
        "msedge.exe",
        "brave.exe",
        "vivaldi.exe",
        "opera.exe",
        "opera_gx.exe",
        "chromium.exe",
        "arc.exe",
        "thorium.exe",
        "browser.exe",
        "whale.exe",
        "comet.exe",
        "iridium.exe",
        "slimjet.exe",
        "maxthon.exe",
        "avastbrowser.exe",
        "avgbrowser.exe",
        "ccleanerbrowser.exe",
        "360chrome.exe",
        "360chromex.exe",
        "360se.exe",
        "qqbrowser.exe",
        "sogouexplorer.exe",
        "ulaa.exe",
    ];

    const FIREFOX_BROWSERS: &'static [&'static str] = &[
        "firefox.exe",
        "librewolf.exe",
        "waterfox.exe",
        "floorp.exe",
        "zen.exe",
        "mullvadbrowser.exe",
        "palemoon.exe",
        "basilisk.exe",
        "seamonkey.exe",
        "icecat.exe",
    ];

    const FIREFOX_PRIVATE_WORDS: &'static [&'static str] = &[
        "tor browser",
        "mullvad browser",
        "private",
        "privat",
        "privát",
        "privāt",
        "privaat",
        "privé",
        "privad",
        "prywatn",
        "pribat",
        "pribad",
        "peribadi",
        "preifat",
        "prevez",
        "ríobháid",
        "rìobhaid",
        "anonim",
        "anonymn",
        "súkrom",
        "zaseb",
        "yksityi",
        "hulið",
        "gizli",
        "məxfi",
        "maxfiy",
        "riêng tư",
        "приват",
        "прыват",
        "поверителн",
        "жекелік",
        "хусус",
        "ιδιωτικ",
        "פרטי",
        "خاص",
        "خصوصی",
        "نجی",
        "ส่วนตัว",
        "ឯកជន",
        "निजी",
        "खाजगी",
        "ব্যক্তিগত",
        "ખાનગી",
        "ਨਿੱਜੀ",
        "ಖಾಸಗಿ",
        "സ്വകാര്യ",
        "கமுக்க",
        "ప్రైవేట్",
        "პირად",
        "գաղտնի",
        "隐私",
        "隱私",
        "無痕",
        "プライベート",
        "사생활",
    ];

    pub fn site_from_address(text: Option<&str>) -> String {
        let Some(raw) = text else {
            return String::new();
        };
        let t = raw.trim();
        if t.is_empty() || t.len() > 2048 || t.chars().any(char::is_whitespace) {
            return String::new();
        }
        let path_at = t.find(['/', '?', '#']);
        let scheme_at = t.find("://").filter(|&i| path_at.is_none_or(|p| i < p));
        let rest = if let Some(idx) = scheme_at {
            let scheme = &t[..idx];
            if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
                return String::new();
            }
            &t[idx + 3..]
        } else {
            let head = &t[..path_at.unwrap_or(t.len())];
            if head.contains(':') && !is_host_port(head) {
                return String::new();
            }
            t
        };

        let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..auth_end];
        if authority.is_empty() {
            return String::new();
        }
        let hostport = match authority.rfind('@') {
            Some(at) => &authority[at + 1..],
            None => authority,
        };
        let host_raw = if hostport.starts_with('[') {
            let Some(end) = hostport.find(']') else {
                return String::new();
            };
            let after = &hostport[end + 1..];
            if !after.is_empty() && !valid_port_suffix(after) {
                return String::new();
            }
            &hostport[..=end]
        } else if let Some(colon) = hostport.find(':') {
            if !valid_port_suffix(&hostport[colon..]) {
                return String::new();
            }
            &hostport[..colon]
        } else {
            hostport
        };

        if host_raw.is_empty() {
            return String::new();
        }
        if host_raw.starts_with('.') || host_raw.ends_with('.') || host_raw.contains("..") {
            return String::new();
        }
        let host = host_raw.to_lowercase();
        let host = host.strip_prefix("www.").unwrap_or(&host);
        if host.contains('.') || host == "localhost" {
            host.to_string()
        } else {
            String::new()
        }
    }

    pub fn is_chromium_browser(process_name: &str) -> bool {
        Self::BROWSERS
            .iter()
            .any(|b| b.eq_ignore_ascii_case(process_name))
    }

    pub fn is_firefox_browser(process_name: &str) -> bool {
        Self::FIREFOX_BROWSERS
            .iter()
            .any(|b| b.eq_ignore_ascii_case(process_name))
    }

    // PRIVACY: Firefox has no badge to read; it puts the private mode label, in its own language, after the last dash of the window title. Tor and Mullvad Browser are always private.
    pub fn firefox_title_is_private(title: &str) -> bool {
        let tail = title_tail(title);
        Self::FIREFOX_PRIVATE_WORDS.iter().any(|w| tail.contains(w))
    }

    pub fn is_private_firefox(w: &WindowInfo) -> bool {
        Self::is_firefox_browser(w.process_name())
            && (Self::firefox_title_is_private(&w.title)
                || w.class_name == "MozillaDialogClass"
                    && WindowInspector::sibling_windows(w.hwnd)
                        .into_iter()
                        .any(|h| Self::firefox_title_is_private(&get_window_text(h))))
    }

    pub fn badge_hides(r: BadgeResult) -> bool {
        // PRIVACY: fail closed by treating CheckFailed and NotChecked the same as Private so unverified browser windows stay masked.
        matches!(
            r,
            BadgeResult::Private | BadgeResult::CheckFailed | BadgeResult::NotChecked
        )
    }

    pub fn hides_browser_window<F>(w: &WindowInfo, badge: Option<F>) -> bool
    where
        F: FnOnce(isize) -> BadgeResult,
    {
        if Self::is_private_firefox(w) {
            return true;
        }
        Self::hides_popup_or_window(w, || WindowInspector::titled_owner(w.hwnd), badge)
    }

    // PRIVACY: menus, address bar lists and hover cards have no title, so they are judged by the browser window that owns them.
    pub fn hides_popup_or_window<F>(
        w: &WindowInfo,
        owner: impl FnOnce() -> Option<(isize, String)>,
        badge: Option<F>,
    ) -> bool
    where
        F: FnOnce(isize) -> BadgeResult,
    {
        let firefox = Self::is_firefox_browser(w.process_name());
        if !firefox && !Self::is_chromium_browser(w.process_name()) {
            return false;
        }
        let (hwnd, title) = if w.title.is_empty() {
            let Some(o) = owner() else { return false };
            o
        } else {
            (w.hwnd, w.title.clone())
        };
        if firefox {
            return Self::firefox_title_is_private(&title);
        }
        let res = match badge {
            Some(f) => f(hwnd),
            None => BadgeResult::CheckFailed,
        };
        Self::badge_hides(res)
    }

    // PRIVACY: Windows shows its own copy in place of a window that does not respond. That copy belongs to dwm.exe, so no exclusion or private-window check can judge it, and it is hidden.
    pub fn is_frozen_copy(w: &WindowInfo) -> bool {
        w.class_name == "Ghost"
            && (w.exe_path.is_empty() || w.process_name().eq_ignore_ascii_case("dwm.exe"))
    }

    pub fn match_deny_lists(w: &WindowInfo, p: &PrivacySettings) -> GuardReason {
        if Self::is_frozen_copy(w) {
            return GuardReason::NotResponding;
        }
        if Self::is_denied_process(&w.exe_path, &p.deny_processes) {
            return GuardReason::DenyProcess;
        }
        if Self::is_denied_path(&w.exe_path, &p.deny_path_prefixes) {
            return GuardReason::DenyPath;
        }
        // PRIVACY: exclusions of ApplicationFrameHost made before Store apps were resolved to their own program keep working.
        if w.class_name == WindowInspector::STORE_FRAME_CLASS
            && Self::is_denied_exe(
                &expand_env_vars(r"%SystemRoot%\System32\ApplicationFrameHost.exe"),
                p,
            )
        {
            return GuardReason::DenyProcess;
        }
        if Self::title_matches(&w.title, &p.deny_title_patterns) {
            return GuardReason::DenyTitle;
        }
        if w.pid != 0 {
            return Self::unknown_program(&w.exe_path, p);
        }
        GuardReason::None
    }

    // PRIVACY: fail closed for an open window when an app or folder exclusion cannot be checked because its program name or folder is unknown.
    fn unknown_program(exe_path: &str, p: &PrivacySettings) -> GuardReason {
        let any = |list: &[String]| list.iter().any(|x| !x.trim().is_empty());
        if exe_path.is_empty() && any(&p.deny_processes) {
            GuardReason::DenyProcess
        } else if !has_folder(exe_path) && any(&p.deny_path_prefixes) {
            GuardReason::DenyPath
        } else {
            GuardReason::None
        }
    }

    pub fn is_denied_exe(exe_path: &str, p: &PrivacySettings) -> bool {
        Self::is_denied_process(exe_path, &p.deny_processes)
            || Self::is_denied_path(exe_path, &p.deny_path_prefixes)
    }

    // PRIVACY: fail closed for sound when an app or folder exclusion cannot be checked because Windows hides the program or the app that hosts it.
    pub fn is_denied_sound(
        exe_path: &str,
        shown_name: &str,
        host_path: Option<&str>,
        p: &PrivacySettings,
    ) -> bool {
        Self::is_denied_exe(exe_path, p)
            || (!shown_name.is_empty() && Self::is_denied_exe(&format!("{shown_name}.exe"), p))
            || host_path.is_some_and(|h| Self::is_denied_exe(h, p))
            || Self::unknown_program(host_path.unwrap_or(exe_path), p) != GuardReason::None
    }

    pub fn evaluate(
        foreground: Option<&WindowInfo>,
        p: &PrivacySettings,
        session_locked: bool,
        any_visible_affinity: bool,
        badge: BadgeResult,
    ) -> GuardDecision {
        if session_locked && p.pause_on_lock {
            return GuardDecision::deny(GuardReason::SessionLocked);
        }
        let Some(fg) = foreground else {
            return GuardDecision::deny(GuardReason::NoForeground);
        };
        let deny = Self::match_deny_lists(fg, p);
        if deny != GuardReason::None {
            return GuardDecision::deny(deny);
        }
        if p.honor_display_affinity && any_visible_affinity {
            return GuardDecision::deny(GuardReason::DisplayAffinity);
        }
        if p.browser_badge_detection && Self::is_private_firefox(fg) {
            return GuardDecision::deny(GuardReason::PrivateBadge);
        }
        if p.browser_badge_detection && Self::is_chromium_browser(fg.process_name()) {
            if badge == BadgeResult::Private {
                return GuardDecision::deny(GuardReason::PrivateBadge);
            }
            // PRIVACY: fail closed when Chromium private-mode detection failed or has not run yet.
            if matches!(badge, BadgeResult::CheckFailed | BadgeResult::NotChecked) {
                return GuardDecision::deny(GuardReason::BadgeCheckFailed);
            }
        }
        GuardDecision::ALLOWED
    }

    pub fn is_denied_process(exe_path: &str, deny_processes: &[String]) -> bool {
        if exe_path.is_empty() {
            return false;
        }
        let name = file_name(exe_path);
        for d in deny_processes {
            let entry = d.trim();
            if entry.is_empty() {
                continue;
            }
            if has_folder(entry) {
                let same = if has_folder(exe_path) {
                    normalize_path(entry).eq_ignore_ascii_case(&normalize_path(exe_path))
                } else {
                    file_name(entry).eq_ignore_ascii_case(name)
                };
                if same {
                    return true;
                }
            } else if entry.eq_ignore_ascii_case(name)
                || format!("{entry}.exe").eq_ignore_ascii_case(name)
            {
                return true;
            }
        }
        false
    }

    pub fn is_denied_path(exe_path: &str, prefixes: &[String]) -> bool {
        if exe_path.is_empty() {
            return false;
        }
        let full = normalize_path(exe_path);
        for raw in prefixes {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let expanded = expand_env_vars(trimmed);
            let prefix = normalize_path(&expanded);
            if prefix.is_empty() {
                continue;
            }
            if full.len() >= prefix.len()
                && full.is_char_boundary(prefix.len())
                && full[..prefix.len()].eq_ignore_ascii_case(&prefix)
                && (full.len() == prefix.len()
                    || prefix.ends_with('\\')
                    || full.as_bytes()[prefix.len()] == b'\\')
            {
                return true;
            }
        }
        false
    }

    pub fn title_matches(title: &str, patterns: &[String]) -> bool {
        if title.is_empty() {
            return false;
        }
        let title_lower = title.to_lowercase();
        for raw in patterns {
            let pat = raw.trim();
            if pat.is_empty() {
                continue;
            }
            let pat_lower = pat.to_lowercase();
            if !pat_lower.contains('*') {
                if title_lower.contains(&pat_lower) {
                    return true;
                }
                continue;
            }
            if glob_contains(&title_lower, &pat_lower) {
                return true;
            }
        }
        false
    }

    pub fn filter_title(title: &str, p: &PrivacySettings) -> String {
        // PRIVACY: strip window titles matching deny_title_patterns before storing metadata.
        if Self::title_matches(title, &p.deny_title_patterns) {
            String::new()
        } else {
            title.to_string()
        }
    }
}

fn is_host_port(t: &str) -> bool {
    let Some(colon) = t.find(':') else {
        return false;
    };
    let before = &t[..colon];
    if before.is_empty() || before.contains('/') {
        return false;
    }
    let after = &t[colon + 1..];
    let port_end = after.find('/').unwrap_or(after.len());
    let port = &after[..port_end];
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
}

fn valid_port_suffix(s: &str) -> bool {
    let Some(rest) = s.strip_prefix(':') else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    rest.parse::<u16>().is_ok()
}

fn glob_contains(text: &str, pattern: &str) -> bool {
    let mut pos = 0usize;
    for piece in pattern.split('*').filter(|s| !s.is_empty()) {
        let Some(idx) = text[pos..].find(piece) else {
            return false;
        };
        pos += idx + piece.len();
    }
    true
}

fn normalize_path(path: &str) -> String {
    let replaced = path.replace('/', "\\");
    full_path(Path::new(&replaced))
        .map(|p| {
            p.to_string_lossy()
                .trim_end_matches('\\')
                .to_string()
        })
        .unwrap_or_else(|_| replaced.trim_end_matches('\\').to_string())
}

fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(rel_end) = input[i + 1..].find('%')
        {
            let name = &input[i + 1..i + 1 + rel_end];
            if !name.is_empty()
                && let Ok(val) = std::env::var(name)
            {
                out.push_str(&val);
                i += rel_end + 2;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}
