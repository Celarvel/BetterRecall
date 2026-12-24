// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Texts of the MCP approval prompt: English templates the agent fills and the prompt window translates.

use serde::{Deserialize, Serialize};

use crate::PrivacySettings;

pub const UNKNOWN_PROGRAM: &str = "An unknown program";
pub const FOOTER: &str = "No answer in 60 seconds counts as Don't allow.";

pub const ALLOW_ONCE: &str = "Allow once";
pub const ALLOW_ALWAYS: &str = "Always allow";
pub const ALLOW_15_MINUTES: &str = "Allow for 15 minutes";
pub const DONT_ALLOW: &str = "Don't allow";

pub const PROGRAM: &str = "Program: {0}";
pub const CLAIM: &str = "It calls itself \"{0}\".";

pub const NOTE_SIGNED_CLAIM: &str = "BetterRecall checked the program's signature, not the name it gives.";
pub const NOTE_UNSIGNED: &str = "The program is not signed, so BetterRecall cannot tell who made it.";
pub const NOTE_TOO_LARGE: &str = "The program is not signed and too large to identify, so BetterRecall asks every time.";
pub const NOTE_ONE_SCRIPT: &str = "This program runs scripts for other programs; an approval here covers only this script.";
pub const NOTE_ANY_SCRIPT: &str = "This program runs scripts for other programs and BetterRecall could not tell which one, so it asks every time.";
pub const NOTE_RELAY_COPY: &str = "This copy is outside the BetterRecall folder and any program can start it, so BetterRecall asks every time.";
pub const NOTE_UNKNOWN: &str = "BetterRecall could not check this program, so it asks every time.";
pub const NOTE_IMAGES: &str = "Screenshots can show anything that was on your screen. The AI and any service it uses will see everything that is not hidden.";
pub const NOTE_REDACTION_OFF: &str = "Redaction is off: the picture is sent as it is.";
pub const NOTE_REDACTION_PART: &str = "Only the kinds of private details that are turned on in Settings are hidden in this picture.";
pub const NOTE_REDACTION_ALL: &str = "Private details that BetterRecall finds are hidden in this picture.";
pub const NOTE_EVERY_CALL: &str = "BetterRecall asks every time for this.";

pub const NOTE_READ: &str = "It can then search and read everything BetterRecall saved.";
pub const NOTE_CLI: &str = "It uses the BetterRecall command line.";
pub const NOTE_READ_UNKNOWN: &str = "BetterRecall could not tell which program this is. An approval ends when the program closes, at the latest after 15 minutes.";

pub const DETAIL_SEND: &str = "It will send the message \"{0}\" to Recall Gate rules that listen for outside or MCP messages.";
pub const DETAIL_RUN: &str = "It will run the Recall Gate rule \"{0}\".";
pub const DETAIL_DELETE: &str = "It will delete the rule \"{0}\":";
pub const DETAIL_CHANGE: &str = "It will change the rule \"{0}\":";
pub const DETAIL_ADD: &str = "It will add the rule \"{0}\":";
pub const DETAIL_SETTINGS: &str = "It will change:";

const DETAIL_HEADS: &[&str] = &[DETAIL_SEND, DETAIL_RUN, DETAIL_DELETE, DETAIL_CHANGE, DETAIL_ADD, DETAIL_SETTINGS, NOTE_REDACTION_OFF, NOTE_REDACTION_PART, NOTE_REDACTION_ALL];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RedactionLevel {
    Off,
    #[default]
    Part,
    All,
}

impl RedactionLevel {
    pub fn of(p: &PrivacySettings) -> Self {
        let kinds = [
            p.redact_passwords,
            p.redact_cards,
            p.redact_ids,
            p.redact_birth_dates,
            p.redact_emails,
            p.redact_phones,
            p.redact_names,
            p.redact_addresses,
        ];
        if kinds.iter().all(|&on| on) {
            Self::All
        } else if kinds.iter().any(|&on| on) {
            Self::Part
        } else {
            Self::Off
        }
    }

    pub const fn note(self) -> &'static str {
        match self {
            Self::Off => NOTE_REDACTION_OFF,
            Self::Part => NOTE_REDACTION_PART,
            Self::All => NOTE_REDACTION_ALL,
        }
    }
}

// PRIVACY: a program or client chooses its own name, so a character that turns or breaks the line could show another name, path or signer.
pub fn plain_name(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => '?',
            c if c.is_control() => '?',
            c => c,
        })
        .collect()
}

pub fn fill(template: &str, arg: &str) -> String {
    template.replacen("{0}", arg, 1)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PromptLine {
    Text { template: String, arg: Option<String> },
    Raw(String),
}

impl PromptLine {
    pub fn text(template: &str) -> Self {
        Self::Text { template: template.to_string(), arg: None }
    }

    pub fn with(template: &str, arg: &str) -> Self {
        Self::Text { template: template.to_string(), arg: Some(arg.to_string()) }
    }

    pub fn english(&self) -> String {
        self.shown(|t| t.to_string())
    }

    pub fn shown(&self, tr: impl Fn(&str) -> String) -> String {
        match self {
            Self::Text { template, arg: Some(arg) } if arg == UNKNOWN_PROGRAM => fill(&tr(template), &tr(arg)),
            Self::Text { template, arg: Some(arg) } => fill(&tr(template), arg),
            Self::Text { template, arg: None } => tr(template),
            Self::Raw(text) => text.clone(),
        }
    }
}

pub fn detail_lines(detail: &str) -> Vec<PromptLine> {
    let mut lines = detail.split('\n');
    let head = lines.next().unwrap_or_default();
    let known = DETAIL_HEADS.iter().find_map(|t| match t.split_once("{0}") {
        Some((before, after)) => head
            .strip_prefix(before)
            .and_then(|r| r.strip_suffix(after))
            .map(|arg| PromptLine::with(t, arg)),
        None => (head == *t).then(|| PromptLine::text(t)),
    });
    std::iter::once(known.unwrap_or_else(|| PromptLine::Raw(head.to_string())))
        .chain(lines.map(|l| PromptLine::Raw(l.to_string())))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptText {
    pub main: PromptLine,
    pub body: Vec<Vec<PromptLine>>,
}

impl PromptText {
    pub fn body_shown(&self, tr: impl Fn(&str) -> String) -> String {
        let paragraphs: Vec<String> = self
            .body
            .iter()
            .map(|p| p.iter().map(|l| l.shown(&tr)).collect::<Vec<_>>().join("\n"))
            .collect();
        paragraphs.join("\n\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_redaction_level_follows_the_switches_m1() {
        let _why = br_testwhy::why!("M1 (0.8.0): prompts said that private details are hidden although redaction was off or only partly on");
        let set = |on| PrivacySettings {
            redact_passwords: on,
            redact_cards: on,
            redact_ids: on,
            redact_birth_dates: on,
            redact_emails: on,
            redact_phones: on,
            redact_names: on,
            redact_addresses: on,
            ..Default::default()
        };
        assert_eq!(RedactionLevel::Off, RedactionLevel::of(&set(false)));
        assert_eq!(RedactionLevel::All, RedactionLevel::of(&set(true)));
        assert_eq!(RedactionLevel::Part, RedactionLevel::of(&PrivacySettings { redact_names: true, ..set(false) }));
        assert_eq!(RedactionLevel::Part, RedactionLevel::of(&PrivacySettings { redact_names: false, ..set(true) }));
    }

    #[test]
    fn only_our_own_words_are_translated_s20_d4() {
        let _why = br_testwhy::why!("s20 D4: approval prompts were always in English; the texts travel as templates, and names, rule text and setting values are never translated or filled again");
        let up = |t: &str| t.to_uppercase();
        assert_eq!("PROGRAM: a {0} b", PromptLine::with(PROGRAM, "a {0} b").shown(up));
        assert_eq!("PROGRAM: AN UNKNOWN PROGRAM", PromptLine::with(PROGRAM, UNKNOWN_PROGRAM).shown(up));
        assert_eq!("Allow once", PromptLine::Raw("Allow once".into()).shown(up));

        for head in DETAIL_HEADS {
            let detail = format!("{}\n+ a = 1\nIt will change:", fill(head, "my \"rule\""));
            let lines = detail_lines(&detail);
            assert!(matches!(&lines[0], PromptLine::Text { template, .. } if template == head), "{head}");
            assert!(lines[1..].iter().all(|l| matches!(l, PromptLine::Raw(_))));
            assert_eq!(detail, lines.iter().map(PromptLine::english).collect::<Vec<_>>().join("\n"));
        }
    }
}
