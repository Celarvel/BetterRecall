// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! AI Rule Assist: system prompt, secret placeholders for a Recall Gate rule before it goes to the AI provider, and putting them back in the answer.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::ai::chat_share::TextRedactor;

pub const GATE_DOCS: &str = include_str!("../../../../../docs/recall-gate/code.mcp.md");

pub const SYSTEM_PROMPT: &str = "You edit Recall Gate rules for BetterRecall. Reply with the complete rule as Recall Gate TOML for the schema in the docs below and nothing else: no prose, no code fences. Never weaken or remove gate.protectSystem, never change BetterRecall settings, never add steps the request did not ask for. Keep every placeholder such as <secret-1> exactly as it is; never invent new placeholders. If the request is unclear or cannot be done with the schema, reply with one line starting with QUESTION: and ask instead of guessing.";

pub const SYSTEM_PROMPT_SUMMARY: &str = "Write only Recall Gate TOML for the given schema, keep placeholders unchanged, never weaken gate.protectSystem or touch settings, ask instead of guessing.";

pub const MAX_RULE_CHARS: usize = 64 * 1024;
pub const MAX_REQUEST_CHARS: usize = 4 * 1024;

const PATTERN_KEYS: [&str; 9] = [
    "text_contains", "text_matches", "title_contains", "title_matches", "pattern", "patterns",
    "match", "contains", "matches",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Redacted {
    pub text: String,
    #[serde(skip)]
    pub secrets: BTreeMap<usize, String>,
    pub count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Restored {
    pub text: String,
    pub dropped: Vec<usize>,
    pub invented: Vec<usize>,
}

pub fn docs_version() -> String {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(GATE_DOCS.as_bytes());
    h.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

fn user_folder() -> Option<String> {
    std::env::var("USERPROFILE").ok().filter(|p| p.len() > 3)
}

fn replace_ci(hay: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return hay.to_string();
    }
    let lower_hay = hay.to_ascii_lowercase();
    let lower_needle = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(hay.len());
    let mut i = 0;
    while let Some(pos) = lower_hay[i..].find(&lower_needle) {
        let at = i + pos;
        out.push_str(&hay[i..at]);
        out.push_str(with);
        i = at + needle.len();
    }
    out.push_str(&hay[i..]);
    out
}

pub fn hide_user_folder(text: &str, folder: Option<&str>) -> String {
    let Some(folder) = folder.filter(|f| f.is_ascii()) else {
        return text.to_string();
    };
    let doubled = folder.replace('\\', "\\\\");
    let forward = folder.replace('\\', "/");
    let t = replace_ci(text, &doubled, "%USERPROFILE%");
    let t = replace_ci(&t, folder, "%USERPROFILE%");
    replace_ci(&t, &forward, "%USERPROFILE%")
}

pub fn token_shaped(s: &str) -> bool {
    let s = s.trim();
    if s.len() < 20 || s.len() > 512 || s.contains(char::is_whitespace) {
        return false;
    }
    if !s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.=+/:".contains(c)) {
        return false;
    }
    if s.contains("://") || s.starts_with('%') {
        return false;
    }
    let digits = s.chars().filter(char::is_ascii_digit).count();
    let letters = s.chars().filter(char::is_ascii_alphabetic).count();
    digits >= 2 && letters >= 4
}

struct Ctx {
    secrets: BTreeMap<usize, String>,
}

impl Ctx {
    fn hold(&mut self, value: &str) -> String {
        if let Some((n, _)) = self.secrets.iter().find(|(_, v)| v.as_str() == value) {
            return format!("<secret-{n}>");
        }
        let n = self.secrets.len() + 1;
        self.secrets.insert(n, value.to_string());
        format!("<secret-{n}>")
    }

    fn url(&mut self, s: &str) -> String {
        let Some(scheme_end) = s.find("://") else {
            return s.to_string();
        };
        let (head, rest) = s.split_at(scheme_end + 3);
        let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(auth_end);
        let authority = match authority.rsplit_once('@') {
            Some((user, host)) => format!("{}@{host}", self.hold(user)),
            None => authority.to_string(),
        };
        let (path, query) = match tail.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (tail, None),
        };
        let mut out = format!("{head}{authority}{path}");
        if let Some(q) = query {
            let (q, frag) = match q.split_once('#') {
                Some((q, f)) => (q, Some(f)),
                None => (q, None),
            };
            let parts: Vec<String> = q
                .split('&')
                .map(|kv| match kv.split_once('=') {
                    Some((k, v)) if !v.is_empty() => format!("{k}={}", self.hold(v)),
                    _ => kv.to_string(),
                })
                .collect();
            out.push('?');
            out.push_str(&parts.join("&"));
            if let Some(f) = frag {
                out.push('#');
                out.push_str(f);
            }
        }
        out
    }
}

enum Frame {
    Table(String),
    Array(String),
}

struct Scan {
    chars: Vec<char>,
    out: String,
    table: String,
    stack: Vec<Frame>,
    pending: String,
    value_key: Option<String>,
}

impl Scan {
    fn expecting_key(&self) -> bool {
        self.value_key.is_none() && matches!(self.stack.last(), None | Some(Frame::Table(_)))
    }

    fn in_headers(&self, key: &str) -> bool {
        let seg_is = |k: &str| k.split('.').any(|p| p.trim() == "headers");
        self.table.rsplit('.').next().is_some_and(|t| t.trim().ends_with("headers"))
            || self.stack.iter().any(|f| match f {
                Frame::Table(k) | Frame::Array(k) => seg_is(k),
            })
            || seg_is(key)
    }

    fn reset_after_value(&mut self) {
        self.value_key = match self.stack.last() {
            Some(Frame::Array(k)) => Some(k.clone()),
            _ => None,
        };
    }

    fn value(&self, raw: &str, ctx: &mut Ctx) -> String {
        let key = self.value_key.clone().unwrap_or_default();
        let last = key.rsplit('.').next().unwrap_or("").trim().to_string();
        if raw.trim().is_empty() || raw.starts_with("<secret-") {
            raw.to_string()
        } else if self.in_headers(&key) || PATTERN_KEYS.contains(&last.as_str()) {
            ctx.hold(raw)
        } else if raw.contains("://") {
            ctx.url(raw)
        } else if token_shaped(raw) {
            ctx.hold(raw)
        } else {
            raw.to_string()
        }
    }

    fn string(&mut self, i: usize, ctx: &mut Ctx) -> usize {
        let c = self.chars[i];
        let triple = i + 2 < self.chars.len() && self.chars[i + 1] == c && self.chars[i + 2] == c;
        let open = if triple { 3 } else { 1 };
        let mut j = i + open;
        let mut raw = String::new();
        let mut closed = false;
        while j < self.chars.len() {
            let d = self.chars[j];
            if c == '"' && d == '\\' && j + 1 < self.chars.len() {
                raw.push(d);
                raw.push(self.chars[j + 1]);
                j += 2;
                continue;
            }
            if d == c && (!triple || (j + 2 < self.chars.len() && self.chars[j + 1] == c && self.chars[j + 2] == c)) {
                closed = true;
                break;
            }
            if d == '\n' && !triple {
                break;
            }
            raw.push(d);
            j += 1;
        }
        let quote: String = std::iter::repeat_n(c, open).collect();
        if self.expecting_key() {
            self.pending.push_str(&raw);
            self.out.push_str(&quote);
            self.out.push_str(&raw);
        } else {
            let v = self.value(&raw, ctx);
            self.out.push_str(&quote);
            self.out.push_str(&v);
        }
        if closed {
            self.out.push_str(&quote);
            j + open
        } else {
            j
        }
    }

    fn run(&mut self, ctx: &mut Ctx) {
        let mut i = 0;
        while i < self.chars.len() {
            let c = self.chars[i];
            match c {
                '#' => {
                    while i < self.chars.len() && self.chars[i] != '\n' {
                        self.out.push(self.chars[i]);
                        i += 1;
                    }
                    continue;
                }
                '"' | '\'' => {
                    i = self.string(i, ctx);
                    continue;
                }
                '[' if self.stack.is_empty() && self.value_key.is_none() && self.pending.trim().is_empty() => {
                    let mut name = String::new();
                    while i < self.chars.len() && self.chars[i] != '\n' {
                        let d = self.chars[i];
                        self.out.push(d);
                        if d == '#' {
                            i += 1;
                            while i < self.chars.len() && self.chars[i] != '\n' {
                                self.out.push(self.chars[i]);
                                i += 1;
                            }
                            break;
                        }
                        name.push(d);
                        i += 1;
                    }
                    self.table = name.trim().trim_matches(|c| c == '[' || c == ']').trim().replace('"', "").to_ascii_lowercase();
                    continue;
                }
                '=' if self.expecting_key() => {
                    self.value_key = Some(self.pending.trim().to_ascii_lowercase());
                    self.pending.clear();
                }
                '{' if !self.expecting_key() => {
                    let k = self.value_key.take().unwrap_or_default();
                    self.stack.push(Frame::Table(k));
                }
                '[' if !self.expecting_key() => {
                    let k = self.value_key.clone().unwrap_or_default();
                    self.stack.push(Frame::Array(k));
                }
                '}' if matches!(self.stack.last(), Some(Frame::Table(_))) => {
                    self.stack.pop();
                    self.pending.clear();
                    self.reset_after_value();
                }
                ']' if matches!(self.stack.last(), Some(Frame::Array(_))) => {
                    self.stack.pop();
                    self.reset_after_value();
                }
                ',' => {
                    if matches!(self.stack.last(), Some(Frame::Table(_))) {
                        self.value_key = None;
                        self.pending.clear();
                    }
                }
                '\n' if self.stack.is_empty() => {
                    self.value_key = None;
                    self.pending.clear();
                }
                _ => {
                    if self.expecting_key() && (c.is_ascii_alphanumeric() || "_-.".contains(c)) {
                        self.pending.push(c);
                    }
                }
            }
            self.out.push(c);
            i += 1;
        }
    }
}

pub fn redact_rule(rule: &str, folder: Option<&str>, text: Option<&dyn TextRedactor>) -> Redacted {
    let mut ctx = Ctx {
        secrets: BTreeMap::new(),
    };
    let mut scan = Scan {
        chars: rule.chars().collect(),
        out: String::with_capacity(rule.len()),
        table: String::new(),
        stack: Vec::new(),
        pending: String::new(),
        value_key: None,
    };
    scan.run(&mut ctx);
    let joined = hide_user_folder(&scan.out, folder);
    let joined = match text {
        Some(r) => r.redact(&joined),
        None => joined,
    };
    Redacted {
        count: ctx.secrets.len(),
        text: joined,
        secrets: ctx.secrets,
    }
}

pub fn redact_for_send(rule: &str, placeholders: bool, text: &dyn TextRedactor) -> Redacted {
    if !placeholders {
        return Redacted {
            text: text.redact(rule),
            ..Default::default()
        };
    }
    redact_rule(rule, user_folder().as_deref(), Some(text))
}

pub fn restore(answer: &str, secrets: &BTreeMap<usize, String>) -> Restored {
    let mut out = String::with_capacity(answer.len());
    let mut used = std::collections::BTreeSet::new();
    let mut invented = Vec::new();
    let mut rest = answer;
    while let Some(at) = rest.find("<secret-") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 8..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty() && after[digits.len()..].starts_with('>') {
            let n: usize = digits.parse().unwrap_or(0);
            match secrets.get(&n) {
                Some(v) => {
                    out.push_str(v);
                    used.insert(n);
                }
                None => {
                    if !invented.contains(&n) {
                        invented.push(n);
                    }
                }
            }
            rest = &after[digits.len() + 1..];
        } else {
            out.push_str("<secret-");
            rest = after;
        }
    }
    out.push_str(rest);
    let dropped = secrets.keys().copied().filter(|n| !used.contains(n)).collect();
    Restored {
        text: out,
        dropped,
        invented,
    }
}

pub fn strip_fences(answer: &str) -> String {
    let t = answer.trim();
    let Some(inner) = t.strip_prefix("```") else {
        return t.to_string();
    };
    let inner = inner.split_once('\n').map(|(_, b)| b).unwrap_or("");
    inner.trim_end().strip_suffix("```").unwrap_or(inner).trim_end().to_string()
}

pub fn user_message(rule_name: &str, redacted_rule: &str, request: &str) -> String {
    format!(
        "Docs version: {}\nRule name: {rule_name}\n\nCurrent rule:\n{redacted_rule}\n\nRequest:\n{request}",
        docs_version()
    )
}

pub fn system_text() -> String {
    format!("{SYSTEM_PROMPT}\n\n# Recall Gate docs\n\n{GATE_DOCS}")
}
