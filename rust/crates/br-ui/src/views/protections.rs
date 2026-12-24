// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! What protects the history on this PC, from the effective settings (0.4.6 S10).

use br_contracts::edition::Feature;

use crate::i18n::{tr, trf};
use crate::mock::Settings;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectionLine {
    pub id: &'static str,
    pub text: String,
    pub settings_key: &'static str,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ProtectionContext {
    pub dev_active: bool,
    pub ocr_ready: bool,
    pub hello_available: bool,
    pub password_set: bool,
}

pub const NO_UNLOCK: &str = "no-unlock";

pub fn ocr_ready(s: &Settings, models: &crate::mock::ModelsList) -> bool {
    s.ocr.enabled
        && (s.ocr.engine == "windows"
            || models.components.iter().any(|c| c.id == "ocr" && c.state == "complete"))
}

// PRIVACY: Report only enforced protections; omit unlock in dev mode, redaction without OCR, and local-only if anything can send captures out.
pub fn protection_lines(s: &Settings, ctx: ProtectionContext) -> Vec<ProtectionLine> {
    let mut out = Vec::new();
    let mut push = |id: &'static str, text: String, settings_key: &'static str| {
        out.push(ProtectionLine { id, text, settings_key });
    };
    let lite_ok = |f: Feature| crate::views::edition::is_on(f, s);

    let unlock = !ctx.dev_active && s.security.require_unlock;
    let no_method =
        !ctx.hello_available && !ctx.password_set && s.security.key_protection != "passphrase";
    let programs_read_on = s.ipc.work_while_locked
        && (s.mcp.enabled || s.ipc.enabled || crate::views::notices::local_api_on(s));
    let mut push_lock = |id, mut text: String, key| {
        if programs_read_on {
            text.push(' ');
            text.push_str(tr("AI apps and scripts can still read it until you press Lock or the panic key."));
        }
        push(id, text, key);
    };
    if unlock && no_method {
        push_lock(
            NO_UNLOCK,
            tr("No unlock password is set yet. Your history is encrypted on this PC and stays locked. BetterRecall asks you to set a password when you open your history, or you can set it in Settings > Privacy & Security > Security. Until then, anyone who uses this Windows account can set it and open your history.").to_string(),
            "security.unlockMethod",
        );
    } else if unlock {
        let with = if ctx.hello_available && (s.security.unlock_method == "hello" || !ctx.password_set) {
            tr("Windows Hello")
        } else if s.security.key_protection == "passphrase"
            && (s.security.unlock_method != "password" || !ctx.password_set)
        {
            tr("your passphrase")
        } else {
            tr("your password")
        };
        let minutes = s.security.background_relock_min;
        let mut text = if minutes <= 0 {
            trf(
                "Your history is encrypted on this PC and opens with {0}. It locks again as soon as you close BetterRecall.",
                &[&with],
            )
        } else {
            trf(
                "Your history is encrypted on this PC and opens with {0}. It locks again {1} minutes after you close BetterRecall.",
                &[&with, &minutes],
            )
        };
        if s.security.lock_on_session_lock {
            text.push(' ');
            text.push_str(tr("It also locks when Windows locks."));
        }
        push_lock("unlock", text, "security.requireUnlock");
    } else {
        push("encrypted", tr("Your history is encrypted on this PC.").to_string(), "security.requireUnlock");
    }

    if s.security.exclude_own_windows && lite_ok(Feature::ExcludeOwnWindows) {
        push(
            "hidden-windows",
            tr("BetterRecall windows are hidden from screenshots, recordings and screen sharing; they show as empty.").to_string(),
            "security.excludeOwnWindows",
        );
    }

    let redact = [
        s.privacy.redact_passwords,
        s.privacy.redact_cards,
        s.privacy.redact_ids,
        s.privacy.redact_birth_dates,
        s.privacy.redact_emails,
        s.privacy.redact_phones,
        s.privacy.redact_names && lite_ok(Feature::NameRedaction),
        s.privacy.redact_addresses && lite_ok(Feature::NameRedaction),
    ];
    if ctx.ocr_ready && redact.iter().any(|on| *on) {
        push(
            "redaction",
            tr("Passwords, card numbers and the other kinds of text you chose are blacked out before anything is saved. Screens that cannot be checked are not saved.").to_string(),
            "privacy.redactPasswords",
        );
    }

    if !s.privacy.deny_processes.is_empty() || !s.privacy.deny_title_patterns.is_empty() {
        push(
            "excluded",
            trf(
                "Apps and windows on the exclusion list are never captured ({0} apps, {1} window titles).",
                &[&s.privacy.deny_processes.len(), &s.privacy.deny_title_patterns.len()],
            ),
            "privacy.denyProcesses",
        );
    }
    if s.privacy.browser_badge_detection {
        push(
            "private-windows",
            tr("Private browser windows are recognized by their badge and skipped.").to_string(),
            "privacy.browserBadgeDetection",
        );
    }

    if s.privacy.nsfw_filter && lite_ok(Feature::NsfwFilter) {
        push("nsfw", tr("Explicit images are filtered out.").to_string(), "privacy.nsfwFilter");
    }

    if crate::views::notices::captures_stay_here(s) {
        push(
            "local-only",
            tr("Your captures stay on this PC unless you turn on AI Features, the MCP server, scripts (IPC), or web requests and integrations in Recall Gate.").to_string(),
            "ai.enabled",
        );
    }

    if !s.hotkeys.panic.trim().is_empty() {
        let text = if s.privacy.panic_purge_minutes > 0 {
            trf(
                "Panic key {0} locks at once; pressed again within 10 seconds, it deletes the last {1} minutes.",
                &[&s.hotkeys.panic, &s.privacy.panic_purge_minutes],
            )
        } else {
            trf("Panic key {0} locks at once.", &[&s.hotkeys.panic])
        };
        push("panic", text, "hotkeys.panic");
    }
    out
}


pub fn redaction_limits_bar(id: &'static str) -> crate::fluent::controls::FluentInfoBar {
    crate::fluent::controls::FluentInfoBar::new(
        id,
        crate::fluent::controls::InfoBarSeverity::Informational,
        tr("Hiding private details is not perfect"),
        tr("BetterRecall hides the private details it recognizes, but it can miss some and hide harmless text by mistake. Pause BetterRecall before you type passwords or do anything sensitive."),
    )
    .closable(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(lines: &[ProtectionLine]) -> Vec<&'static str> {
        lines.iter().map(|l| l.id).collect()
    }

    fn ready() -> ProtectionContext {
        ProtectionContext { dev_active: false, ocr_ready: true, hello_available: true, password_set: true }
    }

    #[test]
    fn lines_follow_effective_settings() {
        let _why = br_testwhy::why!("cde796e: Protections summary must keep Lite NSFW protection, reflect effective settings, and link only valid settings_schema keys (agents.md 3.12, 5)");
        let mut s = Settings::default();
        let full = ids(&protection_lines(&s, ready()));
        s.inference.edition = "lite".to_string();
        let lite = ids(&protection_lines(&s, ready()));
        assert!(lite.contains(&"nsfw"), "{lite:?}");
        s.inference.edition = "full".to_string();
        s.security.exclude_own_windows = false;
        assert!(!ids(&protection_lines(&s, ready())).contains(&"hidden-windows"));
        s.privacy.nsfw_filter = false;
        assert!(!ids(&protection_lines(&s, ready())).contains(&"nsfw"));
        for l in protection_lines(&Settings::default(), ready()) {
            assert!(
                crate::views::settings_schema::sub_of_key(l.settings_key).is_some(),
                "{}",
                l.settings_key
            );
        }
        assert!(full.contains(&"encrypted") || full.contains(&"unlock"));
    }

    #[test]
    fn no_unlock_method_is_said_f5() {
        let _why = br_testwhy::why!("0.7.0 sandbox F5: without Windows Hello and without a password the last onboarding page still said the history opens with your password; it now says that no password is set");
        let mut s = Settings::default();
        s.security.require_unlock = true;
        let none = ProtectionContext { hello_available: false, password_set: false, ..ready() };
        for method in ["hello", "password"] {
            s.security.unlock_method = method.to_string();
            let lines = protection_lines(&s, none);
            let line = lines.iter().find(|l| l.id == NO_UNLOCK).unwrap();
            assert!(line.text.contains("No unlock password"), "{}", line.text);
            assert!(!ids(&lines).contains(&"unlock"));
        }
        let hello = ProtectionContext { password_set: false, ..ready() };
        let lines = protection_lines(&s, hello);
        let line = lines.iter().find(|l| l.id == "unlock").unwrap();
        assert!(line.text.contains("Windows Hello"), "{}", line.text);
    }

    #[test]
    fn unlock_line_names_the_passphrase_l4() {
        let _why = br_testwhy::why!("0.7.0 Lite review L4: with passphrase protection, no Hello and no password the page said the history opens with your password");
        let mut s = Settings::default();
        s.security.require_unlock = true;
        s.security.unlock_method = "hello".to_string();
        s.security.key_protection = "passphrase".to_string();
        let ctx = ProtectionContext { hello_available: false, password_set: false, ..ready() };
        let lines = protection_lines(&s, ctx);
        let line = lines.iter().find(|l| l.id == "unlock").unwrap();
        assert!(line.text.contains("your passphrase"), "{}", line.text);
    }

    #[test]
    fn unlock_line_absent_in_developer_mode() {
        let _why = br_testwhy::why!("documented: Protections summary hides the unlock protection line when Developer Mode relaxes unlock enforcement (agents.md 3.10, 3.12)");
        let mut s = Settings::default();
        s.security.require_unlock = true;
        let on = ids(&protection_lines(&s, ready()));
        assert!(on.contains(&"unlock") && !on.contains(&"encrypted"));
        let dev = ProtectionContext { dev_active: true, ..ready() };
        let off = ids(&protection_lines(&s, dev));
        assert!(!off.contains(&"unlock") && off.contains(&"encrypted"));
    }

    #[test]
    fn unlock_line_names_the_method_and_session_lock() {
        let _why = br_testwhy::why!("documented: Protections unlock line names Windows Hello only when available and reports relock delay and session lock accurately (agents.md 3.12)");
        let mut s = Settings::default();
        s.security.require_unlock = true;
        s.security.unlock_method = "hello".to_string();
        s.security.background_relock_min = 5;
        s.security.lock_on_session_lock = true;
        let line = protection_lines(&s, ready()).into_iter().find(|l| l.id == "unlock").unwrap();
        assert!(line.text.contains("Windows Hello") && line.text.contains('5'), "{}", line.text);
        assert!(line.text.contains("Windows locks"), "{}", line.text);
        let no_hello = ProtectionContext { hello_available: false, ..ready() };
        let line = protection_lines(&s, no_hello).into_iter().find(|l| l.id == "unlock").unwrap();
        assert!(!line.text.contains("Windows Hello"), "{}", line.text);
    }

    #[test]
    fn lock_line_says_that_programs_read_on_h3() {
        let _why = br_testwhy::why!("H3: the lock line said that the history locks when BetterRecall closes, while AI apps and scripts kept reading with ipc.workWhileLocked on; the line names them when one of them is allowed");
        let mut base = Settings::default();
        base.security.require_unlock = true;
        let says = |s: &Settings, ctx| {
            let lines = protection_lines(s, ctx);
            lines.iter().any(|l| (l.id == "unlock" || l.id == NO_UNLOCK) && l.text.contains("until you press Lock"))
        };
        let no_method = ProtectionContext { hello_available: false, password_set: false, ..ready() };
        assert!(!says(&base, ready()));
        let on: [fn(&mut Settings); 3] = [
            |s| s.mcp.enabled = true,
            |s| s.ipc.enabled = true,
            |s| {
                s.gate.enabled = true;
                s.integrations.local_api = true;
            },
        ];
        for turn_on in on {
            let mut s = base.clone();
            turn_on(&mut s);
            assert!(says(&s, ready()) && says(&s, no_method));
            s.ipc.work_while_locked = false;
            assert!(!says(&s, ready()) && !says(&s, no_method));
        }
    }

    #[test]
    fn redaction_line_needs_ocr() {
        let _why = br_testwhy::why!("documented: Protections summary claims redaction protection only when OCR is ready so users are not misled (agents.md 3.12)");
        let mut s = Settings::default();
        s.privacy.redact_passwords = true;
        assert!(ids(&protection_lines(&s, ready())).contains(&"redaction"));
        let no_ocr = ProtectionContext { ocr_ready: false, ..ready() };
        assert!(!ids(&protection_lines(&s, no_ocr)).contains(&"redaction"));
    }

    #[test]
    fn nothing_leaves_line_only_when_ai_and_mcp_off() {
        let _why = br_testwhy::why!("documented: Protections local-only claim must disappear whenever cloud ai.enabled or mcp.enabled is turned on (agents.md 3.10, 3.12)");
        let mut s = Settings::default();
        assert!(ids(&protection_lines(&s, ready())).contains(&"local-only"));
        s.mcp.enabled = true;
        assert!(!ids(&protection_lines(&s, ready())).contains(&"local-only"));
        s.mcp.enabled = false;
        s.ai.enabled = true;
        assert!(!ids(&protection_lines(&s, ready())).contains(&"local-only"));
    }

    #[test]
    fn nothing_leaves_line_agrees_with_home_about_recall_gate_s20_d29() {
        let _why = br_testwhy::why!("s20 D29: the protections list said nothing leaves this PC while Recall Gate hosts, webhooks, Home Assistant or the localhost API were on; it now uses the same check as Home");
        let shown = |s: &Settings| ids(&protection_lines(s, ready())).contains(&"local-only");
        let mut base = Settings::default();
        base.gate.enabled = true;
        assert!(shown(&base));
        let mut s = base.clone();
        s.integrations.http = true;
        s.gate.allow_hosts = vec!["example.com".to_string()];
        assert!(!shown(&s));
        let mut s = base.clone();
        s.integrations.webhooks = true;
        s.gate.allow_hosts = vec!["example.com".to_string()];
        assert!(!shown(&s));
        let mut s = base.clone();
        s.integrations.home_assistant = true;
        s.integrations.home_assistant_url = "http://ha.local:8123".to_string();
        assert!(!shown(&s));
        let mut s = base.clone();
        s.integrations.local_api = true;
        assert!(!shown(&s));
    }

    #[test]
    fn panic_line_mentions_purge_minutes_only_when_set() {
        let _why = br_testwhy::why!("documented: Protections panic line hides when unassigned and mentions purge minutes only when privacy.panicPurgeMinutes > 0 (agents.md 3.10, 3.12)");
        let mut s = Settings::default();
        s.hotkeys.panic = "Ctrl+Alt+P".to_string();
        s.privacy.panic_purge_minutes = 0;
        let l = protection_lines(&s, ready()).into_iter().find(|l| l.id == "panic").unwrap();
        assert!(!l.text.contains("deletes"), "{}", l.text);
        s.privacy.panic_purge_minutes = 15;
        let l = protection_lines(&s, ready()).into_iter().find(|l| l.id == "panic").unwrap();
        assert!(l.text.contains("15"), "{}", l.text);
        s.hotkeys.panic = String::new();
        assert!(!ids(&protection_lines(&s, ready())).contains(&"panic"));
    }
}
