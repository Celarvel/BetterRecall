// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Notifications in the language of the app: English texts are the catalog keys, `{0}` in a key matches what the text holds there.

use std::collections::HashMap;
use std::sync::OnceLock;

use br_contracts::languages::{LANGUAGES, system_code};

const CATALOGS: [&str; 10] = [
    include_str!("../../locales/en.json"),
    include_str!("../../locales/ja.json"),
    include_str!("../../locales/ko.json"),
    include_str!("../../locales/de.json"),
    include_str!("../../locales/zh-CN.json"),
    include_str!("../../locales/es.json"),
    include_str!("../../locales/fr.json"),
    include_str!("../../locales/pt-BR.json"),
    include_str!("../../locales/vi.json"),
    include_str!("../../locales/ru.json"),
];

const BLOCKED_RULE: &str = "Blocked the rule \"{0}\" because it {1}. Recall Gate protection is on in Settings.";

struct Template {
    key: &'static str,
    parts: Vec<&'static str>,
    literal: usize,
}

struct Catalog {
    texts: HashMap<&'static str, String>,
    templates: Vec<Template>,
    gap: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lang(usize);

impl Lang {
    pub fn of(setting: &str) -> Self {
        let code = if setting == "auto" { system_code() } else { setting };
        Self(LANGUAGES.iter().position(|(c, _)| *c == code).unwrap_or(0))
    }

    fn catalog(self) -> Option<&'static Catalog> {
        static LOADED: [OnceLock<Catalog>; 10] = [const { OnceLock::new() }; 10];
        Some(LOADED.get(self.0)?.get_or_init(|| load(self.0)))
    }

    pub fn say(self, text: &str) -> String {
        self.catalog()
            .and_then(|c| c.sentences(text))
            .unwrap_or_else(|| text.to_string())
    }

    // PRIVACY: a rule writes its own notification; only the texts BetterRecall sends about its rules are looked up, so the words of a rule stay as they were written.
    pub fn say_about_rules(self, title: &str, text: &str) -> String {
        let Some(c) = self.catalog().filter(|_| title == "Recall Gate") else {
            return text.to_string();
        };
        let about_rules = text.ends_with('.') && (text.contains("Recall Gate rule") || text.contains("rules file"));
        if let Some(t) = c.texts.get(text).filter(|_| about_rules) {
            return t.clone();
        }
        let blocked = parts_of(BLOCKED_RULE);
        match (c.texts.get(BLOCKED_RULE), args_in(&blocked, text)) {
            (Some(t), Some(args)) => match args[..] {
                [rule, reason] => fill(t, &[rule.to_string(), c.arg(reason)]),
                _ => text.to_string(),
            },
            _ => text.to_string(),
        }
    }

    pub fn fill(self, key: &str, args: &[String]) -> String {
        fill(self.catalog().and_then(|c| c.texts.get(key)).map_or(key, String::as_str), args)
    }

    pub fn gap(self) -> &'static str {
        self.catalog().map_or(" ", |c| c.gap)
    }
}

impl Catalog {
    fn one(&self, text: &str) -> Option<String> {
        if let Some(t) = self.texts.get(text) {
            return Some(t.clone());
        }
        self.templates.iter().find_map(|t| {
            let args = args_in(&t.parts, text)?;
            let args: Vec<String> = args.into_iter().map(|a| self.arg(a)).collect();
            Some(fill(self.texts.get(t.key)?, &args))
        })
    }

    fn arg(&self, value: &str) -> String {
        let items: Vec<&str> = value.split(", ").collect();
        let mut out = Vec::new();
        let mut from = 0;
        while from < items.len() {
            let found = (from + 1..=items.len())
                .rev()
                .find_map(|to| Some((to, self.texts.get(items[from..to].join(", ").as_str())?.clone())));
            let (to, text) = found.unwrap_or_else(|| (from + 1, items[from].to_string()));
            out.push(text);
            from = to;
        }
        out.join(", ")
    }

    fn sentences(&self, text: &str) -> Option<String> {
        if let Some(t) = self.one(text) {
            return Some(t);
        }
        let ends: Vec<usize> = text.match_indices(". ").map(|(i, _)| i + 1).collect();
        ends.into_iter().rev().find_map(|end| {
            let first = self.one(&text[..end])?;
            let rest = self.sentences(&text[end + 1..])?;
            Some(format!("{first}{}{rest}", self.gap))
        })
    }
}

fn load(slot: usize) -> Catalog {
    let texts: HashMap<String, String> = serde_json::from_str(CATALOGS[slot]).unwrap_or_default();
    let texts: HashMap<&'static str, String> =
        texts.into_iter().map(|(k, v)| (&*Box::leak(k.into_boxed_str()), v)).collect();
    let mut templates: Vec<Template> = texts
        .keys()
        .filter(|k| k.contains("{0}"))
        .map(|key| {
            let parts = parts_of(key);
            let literal = parts.iter().map(|p| p.len()).sum();
            Template { key, parts, literal }
        })
        .collect();
    templates.sort_by(|a, b| b.literal.cmp(&a.literal).then(a.key.cmp(b.key)));
    let gap = if matches!(LANGUAGES[slot].0, "ja" | "zh-CN") { "" } else { " " };
    Catalog { texts, templates, gap }
}

fn parts_of(key: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = key;
    for n in 0.. {
        let mark = format!("{{{n}}}");
        let Some(at) = rest.find(&mark) else {
            break;
        };
        parts.push(&rest[..at]);
        rest = &rest[at + mark.len()..];
    }
    parts.push(rest);
    parts
}

fn args_in<'a>(parts: &[&str], text: &'a str) -> Option<Vec<&'a str>> {
    let (first, others) = parts.split_first()?;
    let (last, middle) = others.split_last()?;
    let mut rest = text.strip_prefix(first)?.strip_suffix(last)?;
    let mut args = Vec::new();
    for part in middle {
        let at = rest.find(part)?;
        args.push(&rest[..at]);
        rest = &rest[at + part.len()..];
    }
    args.push(rest);
    Some(args)
}

fn fill(template: &str, args: &[String]) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        let arg = rest.find('}').and_then(|end| Some((end, args.get(rest[1..end].parse::<usize>().ok()?)?)));
        match arg {
            Some((end, value)) => {
                out.push_str(value);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::agent_host::AgentHost;
    use crate::host::storage_guard::StorageDecision;
    use br_contracts::{ActiveFallback, Edition};
    use br_core::CommandProcessor;

    fn sent() -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for c in ["ocr-windows", "whisper-off", "backup-failed", "no-unlock-password", "recovery-code", "restore-unread", "restored-rules", "local-ai", "isolation-process-dacl", "isolation-wer", "isolation-replay-lock", "device-embedder", "device-ner", "device-other", "other"] {
            let f = ActiveFallback { id: c.to_string(), component: c.to_string(), fallback: String::new(), device: None, failures: 1, since_unix_ms: 0 };
            let (title, body) = crate::host::fallbacks::balloon_text(&f);
            out.push(title.to_string());
            out.push(body);
        }
        for (id, what) in [("shortage", "slow"), ("shortage", "speech"), ("shortage", "memory"), ("hardware-moved", "")] {
            let f = ActiveFallback { id: id.to_string(), component: id.to_string(), fallback: what.to_string(), device: None, failures: 1, since_unix_ms: 0 };
            let (title, body) = crate::host::fallbacks::balloon_text(&f);
            out.push(title.to_string());
            out.push(body);
        }
        for (images, unreadable) in [(0, true), (1, false), (7, false), (7, true)] {
            out.push(CommandProcessor::images_left_text(images, unreadable));
        }
        for n in [None, Some(1), Some(3)] {
            for edition in [Edition::Full, Edition::Lite] {
                for build in [19_045, 26_100] {
                    out.push(CommandProcessor::replays_kept_text(n, edition, build));
                }
            }
        }
        for (deleted, kept) in [(true, 0), (true, 1), (false, 2)] {
            out.push(AgentHost::panic_result_text("Locked", 5, deleted, kept));
        }
        out.push(AgentHost::month_set_aside_text("2026-12"));
        out.push(AgentHost::images_lost_text("2026-12", 3));
        for why in ["disk", "floor", "limit"] {
            out.push(StorageDecision { pause: true, notify: true, deleted: 0, why }.note(&Default::default()));
        }
        for held in [1, 4] {
            out.extend(br_contracts::notifications::held_summary(held).map(|(_, b)| b));
        }
        out.push("BetterRecall is locked. Press Ctrl+Alt+P again within 10 seconds to delete the last 5 min. Older history is kept.".to_string());
        out.push("BetterRecall is locked. Choose Panic again within 10 seconds to delete the last 5 min. Older history is kept.".to_string());
        out
    }

    #[test]
    fn every_notification_is_translated_and_fits() {
        let _why = br_testwhy::why!("0.8.0 r6 10: notifications of the agent were English in every language; each one is looked up, and Windows cuts a text after 255 characters");
        let mut long = Vec::new();
        for (code, _) in &LANGUAGES[1..] {
            for en in sent() {
                let got = Lang::of(code).say(&en);
                assert_ne!(en, got, "{code} has no text for this");
                let units = got.encode_utf16().count();
                if units > 255 {
                    long.push(format!("{code}: {units}, English {}: {got}", en.len()));
                }
            }
        }
        assert!(long.is_empty(), "{}", long.join("\n"));
    }

    #[test]
    fn the_tray_menu_and_tip_are_translated() {
        let _why = br_testwhy::why!("0.8.0 F16: the tray menu was English in every language; each item and each status is looked up");
        let quoted = |source: &'static str, from: &str, to: &str, mark: &str| -> Vec<String> {
            let part = &source[source.find(from).unwrap()..];
            let part = &part[..part.find(to).unwrap()];
            part.split(mark).skip(1).filter_map(|p| p.split('"').next()).map(str::to_string).collect()
        };
        let menu = include_str!("message_window.rs");
        let status = include_str!("agent_host/status.rs");
        let mut texts = quoted(menu, "fn show_menu", "TrackPopupMenuEx(", "Some(\"");
        assert!(texts.len() >= 10, "{texts:?}");
        texts.extend(quoted(status, "fn status_line", "fn raise_status", "\"").into_iter().filter(|t| {
            ["Paused", "Capturing", "Not ", "Waiting", "Locked", "Starting", "BetterRecall's"].iter().any(|s| t.starts_with(s)) && !t.contains("{by}") && !t.ends_with(' ')
        }));
        assert!(texts.len() >= 30, "{texts:?}");
        texts.extend(br_contracts::performance::PerfMode::ALL.map(|m| m.label().to_string()));
        texts.extend(br_contracts::bypass::BypassFeature::ALL.map(|f| f.label().to_string()));
        texts.extend(
            [
                crate::host::message_window::PANIC_TEXT,
                "Panic: delete the last 5 min",
                "Performance and Quality Limit",
                "Performance and Quality Limit (on battery)",
                "BetterRecall (update available)",
                "Without asking until 12:10",
                "Without asking: Until I turn it off",
                "Paused until 12:10",
                "Paused by Claude",
                "Paused by Claude until 12:10",
                "Capturing (keyframe budget: Fast, waiting 3)",
            ]
            .map(str::to_string),
        );
        for (code, _) in &LANGUAGES[1..] {
            let lang = Lang::of(code);
            for en in &texts {
                let known = lang.catalog().and_then(|c| c.one(en)).is_some();
                assert!(known, "{code} has no text for {en:?}");
            }
        }
    }

    #[test]
    fn the_words_of_a_rule_stay_as_written() {
        let _why = br_testwhy::why!("0.8.0 r6 10: translated notifications must not change what a rule of the user shows, not even a word that is also a name in the app");
        let de = Lang::of("de");
        assert_eq!("Search", de.say_about_rules("Recall Gate", "Search"));
        assert_eq!("BetterRecall is locked.", de.say_about_rules("My rule", "BetterRecall is locked."));
        assert_eq!(
            "Die Regel „Search“ wurde blockiert. Grund: sie ändert die Registrierung. Der Schutz von Recall Gate ist in den Einstellungen an.",
            de.say_about_rules("Recall Gate", "Blocked the rule \"Search\" because it changes the registry. Recall Gate protection is on in Settings.")
        );
        assert_eq!("Some text. Another one.", de.say("Some text. Another one."));
        assert_eq!(
            "Der Datenschutz wurde verringert: Passwörter verbergen, etwas",
            de.say("Privacy protection was lowered: Hide passwords, etwas")
        );
    }
}
