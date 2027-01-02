// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! What protects the history on this PC, from the effective settings (0.4.6 S10).

use br_contracts::edition::Feature;

use crate::i18n::{tr, trf, trn};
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
    pub names_missing: bool,
    pub exits: crate::mock::types::AgentExits,
}

pub const NO_UNLOCK: &str = "no-unlock";

pub fn names_missing(warnings: &[String]) -> bool {
    warnings.iter().any(|w| w == "ner-unavailable")
}

pub fn ocr_ready(s: &Settings, models: &crate::mock::ModelsList, warnings: &[String]) -> bool {
    s.ocr.enabled
        && if s.ocr.engine == "windows" {
            !warnings.iter().any(|w| w.starts_with("ocr-windows-language"))
        } else {
            models.components.iter().any(|c| c.id == "ocr" && c.state == "complete")
        }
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
    let programs_allowed = s.mcp.enabled || s.ipc.enabled || crate::views::notices::local_api_on(s);
    let programs_read_on = s.ipc.work_while_locked
        && programs_allowed;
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
        let open_for = i64::from(s.security.unlock_timeout_min);
        if programs_allowed && !s.ipc.work_while_locked && open_for > 0 {
            text.push(' ');
            text.push_str(&trn(
                open_for,
                "AI apps and scripts can still read it for {0} minute after you unlock it, even when BetterRecall is closed.",
                "AI apps and scripts can still read it for {0} minutes after you unlock it, even when BetterRecall is closed.",
            ));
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

    let names = lite_ok(Feature::NameRedaction) && !ctx.names_missing;
    let redact: Vec<&str> = [
        (s.privacy.redact_passwords, "Passwords"),
        (s.privacy.redact_cards, "Card numbers"),
        (s.privacy.redact_ids, "ID numbers"),
        (s.privacy.redact_birth_dates, "Birth dates"),
        (s.privacy.redact_emails, "Email addresses"),
        (s.privacy.redact_phones, "Phone numbers"),
        (s.privacy.redact_names && names, "Names"),
        (s.privacy.redact_addresses && names, "Addresses"),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, label)| tr(label))
    .collect();
    if ctx.ocr_ready && !redact.is_empty() {
        let list = redact.join(", ");
        push(
            "redaction",
            if s.privacy.require_text_recognition {
                trf("Blacked out before anything is saved: {0}. Screens that cannot be checked are not saved.", &[&list])
            } else {
                trf("Blacked out before anything is saved: {0}. While text recognition is not available, screens are saved without text redaction.", &[&list])
            },
            "privacy.redactPasswords",
        );
    }

    let (apps, folders, titles) = (
        s.privacy.deny_processes.len(),
        s.privacy.deny_path_prefixes.len(),
        s.privacy.deny_title_patterns.len(),
    );
    if apps + folders + titles > 0 {
        push(
            "excluded",
            trf(
                "Apps and windows on the exclusion lists are never captured ({0} apps, {1} folders, {2} window titles).",
                &[&apps, &folders, &titles],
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

    if crate::views::notices::captures_stay_here(s, ctx.exits) {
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


pub fn text_reading_off_note(s: &Settings) -> Option<&'static str> {
    let names = crate::views::edition::is_on(Feature::NameRedaction, s);
    let p = &s.privacy;
    let patterns = p.redact_cards || p.redact_ids || p.redact_birth_dates || p.redact_emails || p.redact_phones;
    if s.ocr.enabled {
        return None;
    }
    let speech = crate::views::edition::is_on(Feature::Audio, s);
    if p.redact_passwords {
        Some(if speech {
            tr("Text recognition is off. Redaction covers window titles, speech and password boxes, but not other text in saved pictures and saved replays.")
        } else {
            tr("Text recognition is off. Redaction covers window titles and password boxes, but not other text in saved pictures.")
        })
    } else if patterns {
        Some(if speech {
            tr("Text recognition is off. Redaction covers window titles and speech, but not text in saved pictures and saved replays.")
        } else {
            tr("Text recognition is off. Redaction covers window titles, but not text in saved pictures.")
        })
    } else {
        (names && (p.redact_names || p.redact_addresses)).then(|| tr("Nothing is redacted while text recognition is off."))
    }
}

pub fn no_reader_text(windows_engine: bool, saves: bool, replays: bool) -> &'static str {
    if windows_engine && saves && replays {
        tr("Windows has no language with text recognition installed, so private text cannot be found and stays readable in the saved pictures and saved replays. Add a language in Windows Settings > Time & language > Language & region, or choose BetterRecall OCR in Settings > Capture & Search > Text recognition.")
    } else if windows_engine && saves {
        tr("Windows has no language with text recognition installed, so private text cannot be found and stays readable in the saved pictures. Add a language in Windows Settings > Time & language > Language & region, or choose BetterRecall OCR in Settings > Capture & Search > Text recognition.")
    } else if windows_engine {
        tr("Windows has no language with text recognition installed, so private text cannot be found. Add a language in Windows Settings > Time & language > Language & region, or choose BetterRecall OCR in Settings > Capture & Search > Text recognition.")
    } else if saves && replays {
        tr("Text recognition is not installed, so passwords, card numbers and other private text stay readable in the saved pictures and saved replays. Download it in Settings > Inference & Performance > Models.")
    } else if saves {
        tr("Text recognition is not installed, so passwords, card numbers and other private text stay readable in the saved pictures. Download it in Settings > Inference & Performance > Models.")
    } else if replays {
        tr("Text recognition is not installed, so BetterRecall cannot hide passwords, card numbers and other private text. Until you download it in Settings > Inference & Performance > Models, new screens are dropped and replays stay black.")
    } else {
        tr("Text recognition is not installed, so BetterRecall cannot hide passwords, card numbers and other private text. Until you download it in Settings > Inference & Performance > Models, new screens are dropped.")
    }
}

pub fn missing_redaction_note(s: &Settings, ctx: ProtectionContext) -> Option<&'static str> {
    if !s.ocr.enabled {
        return text_reading_off_note(s);
    }
    let redacts = protection_lines(s, ProtectionContext { ocr_ready: true, ..ctx }).iter().any(|l| l.id == "redaction");
    let replays = crate::views::edition::is_on(Feature::InstantReplay, s);
    (redacts && !ctx.ocr_ready)
        .then(|| no_reader_text(s.ocr.engine == "windows", !s.privacy.require_text_recognition, replays))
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
        ProtectionContext { dev_active: false, ocr_ready: true, hello_available: true, password_set: true, ..Default::default() }
    }

    #[test]
    fn the_redaction_line_promises_only_what_is_set_s26_e4() {
        let _why = br_testwhy::why!("sweep 26 E4: the redaction line said that screens that cannot be checked are not saved, also with that protection off; with it off the line says that such screens are saved without text redaction");
        let line = |required: bool| {
            let mut s = Settings::default();
            s.privacy.require_text_recognition = required;
            protection_lines(&s, ready()).into_iter().find(|l| l.id == "redaction").expect("redaction line").text
        };
        assert!(line(true).contains("cannot be checked, it is not saved"), "{}", line(true));
        assert!(!line(false).contains("not saved") && line(false).contains("saved without text redaction"), "{}", line(false));
    }

    #[test]
    fn the_last_guide_page_says_why_redaction_is_missing_v2() {
        let _why = br_testwhy::why!("V2 (Optiplex 0.7.1 Lite): without working text recognition the last page of the first-run guide only left the redaction line out; it says why, in Full and Lite");
        for edition in ["full", "lite"] {
            let mut s = Settings::default();
            s.inference.edition = edition.to_string();
            let missing = ProtectionContext { ocr_ready: false, ..ready() };
            assert_eq!(None, missing_redaction_note(&s, ready()));
            s.ocr.engine = "windows".to_string();
            assert!(missing_redaction_note(&s, missing).unwrap().starts_with("Windows has no language"));
            s.ocr.engine = "auto".to_string();
            assert!(missing_redaction_note(&s, missing).unwrap().starts_with("Text recognition is not installed"));
            s.privacy.require_text_recognition = false;
            assert!(missing_redaction_note(&s, missing).unwrap().contains("stay readable in the saved pictures"));
            s.ocr.enabled = false;
            assert!(missing_redaction_note(&s, missing).is_some());
            assert_eq!(text_reading_off_note(&s), missing_redaction_note(&s, missing));
        }
    }

    #[test]
    fn readable_replays_are_named_where_replays_exist() {
        let _why = br_testwhy::why!("0.8.0: with 'Save only with text recognition' off and no text recognition saved replays are readable too, but the banner, the uninstall question and the last guide page named only pictures; Full names both, Lite has no replays");
        for (edition, replays) in [("full", true), ("lite", false)] {
            let mut s = Settings::default();
            s.inference.edition = edition.to_string();
            s.privacy.require_text_recognition = false;
            let note = missing_redaction_note(&s, ProtectionContext { ocr_ready: false, ..ready() }).unwrap();
            assert!(note.contains("saved pictures"), "{note}");
            assert_eq!(replays, note.contains("saved replays"), "{note}");
            s.ocr.engine = "windows".to_string();
            let note = missing_redaction_note(&s, ProtectionContext { ocr_ready: false, ..ready() }).unwrap();
            assert!(note.starts_with("Windows has no language") && note.contains("readable in the saved pictures"), "{note}");
            assert_eq!(replays, note.contains("saved replays"), "{note}");
        }
    }

    #[test]
    fn the_lite_guide_says_nothing_of_replays() {
        let _why = br_testwhy::why!("0.8.0 text review: without text recognition the last guide page of Lite, which has no replays, said that replays stay black");
        for (edition, replays) in [("full", true), ("lite", false)] {
            let mut s = Settings::default();
            s.inference.edition = edition.to_string();
            let note = missing_redaction_note(&s, ProtectionContext { ocr_ready: false, ..ready() }).unwrap();
            assert!(note.contains("new screens are not saved"), "{note}");
            assert_eq!(replays, note.contains("replays"), "{note}");
        }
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
    fn redaction_says_what_it_covers_while_text_reading_is_off() {
        let _why = br_testwhy::why!("V2 (B17): with 'Read text in screenshots' off screens were saved with readable text while the Redaction page showed the switches as On and said nothing");
        let mut s = Settings::default();
        s.ocr.enabled = true;
        assert_eq!(None, text_reading_off_note(&s));
        s.ocr.enabled = false;
        assert!(text_reading_off_note(&s).unwrap().contains("speech"));
        assert!(text_reading_off_note(&s).unwrap().ends_with("saved pictures and saved replays."), "replays have no text masks either");
        s.inference.edition = "lite".to_string();
        assert!(!text_reading_off_note(&s).unwrap().contains("speech") && !text_reading_off_note(&s).unwrap().contains("replays"));
        s.inference.edition = "full".to_string();
        let p = &mut s.privacy;
        for on in [
            &mut p.redact_passwords,
            &mut p.redact_cards,
            &mut p.redact_ids,
            &mut p.redact_birth_dates,
            &mut p.redact_emails,
            &mut p.redact_phones,
            &mut p.redact_names,
            &mut p.redact_addresses,
        ] {
            *on = false;
        }
        assert_eq!(None, text_reading_off_note(&s));
    }

    #[test]
    fn the_note_names_only_what_the_switches_cover() {
        let _why = br_testwhy::why!("W3 (V2 review): with text recognition off the note promised hidden password boxes although that switch was off, and promised window titles and speech although names and addresses need text recognition");
        let mut s = Settings::default();
        s.ocr.enabled = false;
        s.privacy.redact_passwords = false;
        s.privacy.redact_cards = true;
        let note = text_reading_off_note(&s).unwrap();
        assert!(note.contains("window titles and speech") && !note.contains("password"));
        s.inference.edition = "lite".to_string();
        let note = text_reading_off_note(&s).unwrap();
        assert!(note.contains("window titles") && !note.contains("speech") && !note.contains("password"));
        s.inference.edition = "full".to_string();
        let p = &mut s.privacy;
        for on in [
            &mut p.redact_cards,
            &mut p.redact_ids,
            &mut p.redact_birth_dates,
            &mut p.redact_emails,
            &mut p.redact_phones,
            &mut p.redact_addresses,
        ] {
            *on = false;
        }
        s.privacy.redact_names = true;
        assert_eq!(Some("Nothing is redacted while text recognition is off."), text_reading_off_note(&s));
        s.inference.edition = "lite".to_string();
        assert_eq!(None, text_reading_off_note(&s));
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
    fn windows_text_recognition_without_a_language_is_not_ready() {
        let _why = br_testwhy::why!("V4 (B17): the protections list promised blacked out text for Windows OCR although Windows had no usable language");
        let mut s = Settings::default();
        s.ocr.enabled = true;
        s.ocr.engine = "windows".to_string();
        let models = crate::mock::ModelsList {
            models_dir: String::new(),
            repo: String::new(),
            revision: String::new(),
            components: Vec::new(),
            full_bytes: 0,
            minimal_bytes: 0,
            lite_bytes: 0,
            variant_bytes: 0,
            free_bytes: 0,
            downloading: false,
            needed: Vec::new(),
            waits_for_unmetered: Vec::new(),
            agent_download: None,
        };
        assert!(ocr_ready(&s, &models, &[]));
        assert!(!ocr_ready(&s, &models, &["ocr-windows-language".to_string()]));
    }

    #[test]
    fn missing_name_detector_takes_names_off_the_list_m8() {
        let _why = br_testwhy::why!("M8: the protections list said that names and addresses are blacked out while their detector was missing and they were stored as they are; the list leaves them out while ner-unavailable is reported");
        let mut s = Settings::default();
        s.privacy.redact_names = true;
        s.privacy.redact_addresses = true;
        let line = |ctx| protection_lines(&s, ctx).into_iter().find(|l| l.id == "redaction").unwrap().text;
        assert!(line(ready()).contains("Names") && line(ready()).contains("Addresses"));
        let missing = ProtectionContext { names_missing: names_missing(&["ner-unavailable".to_string()]), ..ready() };
        assert!(!line(missing).contains("Names") && !line(missing).contains("Addresses") && line(missing).contains("Passwords"));
        assert!(!names_missing(&["ocr-failing".to_string()]));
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
        let minutes = crate::views::settings_schema::find_descriptor("security.unlockTimeoutMin").unwrap();
        for turn_on in on {
            let mut s = base.clone();
            turn_on(&mut s);
            assert!(says(&s, ready()) && says(&s, no_method));
            assert!(!minutes.is_enabled(&s), "the minutes have no effect");
            s.ipc.work_while_locked = false;
            assert!(!says(&s, ready()) && !says(&s, no_method));
            assert!(minutes.is_enabled(&s));
            let after = |s: &Settings| protection_lines(s, ready()).iter().any(|l| l.id == "unlock" && l.text.contains("for 15 minutes after you unlock it"));
            assert!(after(&s), "Optiplex 0.7.0: the line said only that the history locks when BetterRecall closes");
            s.security.unlock_timeout_min = 0;
            assert!(!after(&s));
            assert!(!after(&base), "nothing is allowed");
        }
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

    #[test]
    fn redaction_and_exclusion_lines_name_what_is_on_h4_h5() {
        let _why = br_testwhy::why!("s21 H4 H5: the redaction line claimed passwords and card numbers while both were off, and an excluded folder alone gave no line; both lines are built from the settings now");
        let mut s = Settings::default();
        s.privacy.redact_passwords = false;
        s.privacy.redact_cards = false;
        s.privacy.redact_emails = true;
        s.privacy.deny_processes.clear();
        s.privacy.deny_title_patterns.clear();
        s.privacy.deny_path_prefixes = vec!["C:\\Private".to_string()];
        let lines = protection_lines(&s, ready());
        let text = |id: &str| lines.iter().find(|l| l.id == id).map(|l| l.text.clone()).unwrap_or_default();
        assert!(text("redaction").contains("Email addresses"), "{}", text("redaction"));
        assert!(!text("redaction").to_lowercase().contains("password"), "{}", text("redaction"));
        assert!(!text("redaction").to_lowercase().contains("card"), "{}", text("redaction"));
        assert!(text("excluded").contains("1 folders"), "{}", text("excluded"));
        s.privacy.deny_path_prefixes.clear();
        assert!(!ids(&protection_lines(&s, ready())).contains(&"excluded"));
    }
}
