// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! AI Rule Assist: system prompt, secret placeholders for a Recall Gate rule before it goes to the AI provider, and putting them back in the answer.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use fancy_regex::Regex;
use serde::Serialize;

use crate::ai::chat_share::TextRedactor;
use crate::text_redaction::merge;

pub const GATE_DOCS: &str = include_str!("../../../../../docs/system/recall-gate/code.mcp.md");

pub const SYSTEM_PROMPT: &str = "You edit Recall Gate rules for BetterRecall. Reply with the complete rule as Recall Gate TOML for the schema in the docs below and nothing else: no prose, no code fences. Never weaken or remove gate.protectSystem, never change BetterRecall settings, never add steps the request did not ask for. Keep every placeholder such as <secret-1>, and the folder %USERPROFILE%, exactly as it is, also inside a longer value; never invent new placeholders. If the request is unclear or cannot be done with the schema, reply with one line starting with QUESTION: and ask instead of guessing.";

pub const SYSTEM_PROMPT_SUMMARY: &str = "Write only Recall Gate TOML for the given schema, keep placeholders unchanged, never weaken gate.protectSystem or touch settings, ask instead of guessing.";

pub const MAX_RULE_CHARS: usize = 64 * 1024;
pub const MAX_REQUEST_CHARS: usize = 4 * 1024;

const PATTERN_KEYS: [&str; 9] = [
    "text_contains", "text_matches", "title_contains", "title_matches", "pattern", "patterns",
    "match", "contains", "matches",
];

pub(crate) const USER_FOLDER: &str = "%USERPROFILE%";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quote {
    Basic,
    Literal,
    Bare,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Redacted {
    pub text: String,
    #[serde(skip)]
    pub name: String,
    #[serde(skip)]
    pub request: String,
    #[serde(skip)]
    pub secrets: BTreeMap<usize, String>,
    pub count: usize,
    #[serde(skip)]
    quotes: BTreeMap<usize, Quote>,
    #[serde(skip)]
    folder: Option<String>,
    #[serde(skip)]
    outside_rule: BTreeSet<usize>,
}

impl Redacted {
    pub fn hides_user_folder(&self) -> bool {
        self.folder.is_some()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Restored {
    pub text: String,
    pub dropped: Vec<usize>,
    pub invented: Vec<usize>,
    #[serde(skip)]
    pub filled: Vec<(usize, usize)>,
}

pub fn docs_version() -> String {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(GATE_DOCS.as_bytes());
    h.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

fn user_folder() -> Option<String> {
    std::env::var("USERPROFILE").ok().filter(|p| p.len() > 3)
}

fn starts_with_part(text: &str, part: &str) -> Option<usize> {
    let mut chars = text.chars();
    let mut len = 0;
    for p in part.chars() {
        let c = chars.next()?;
        if c != p && !c.to_lowercase().eq(p.to_lowercase()) {
            return None;
        }
        len += c.len_utf8();
    }
    Some(len)
}

fn folder_len(text: &str, folder: &str) -> Option<usize> {
    let mut len = 0;
    for (i, part) in folder.split(['\\', '/']).filter(|p| !p.is_empty()).enumerate() {
        if i > 0 {
            let rest = &text[len..];
            let gap = rest.len() - rest.trim_start_matches(['\\', '/']).len();
            if gap == 0 {
                return None;
            }
            len += gap;
        }
        len += starts_with_part(&text[len..], part)?;
    }
    (len > 0).then_some(len)
}

fn folder_spans(text: &str, folder: &str) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (i, _) in text.char_indices() {
        if out.last().is_none_or(|&(_, e)| i >= e)
            && let Some(len) = folder_len(&text[i..], folder)
        {
            out.push((i, i + len));
        }
    }
    out
}

fn folder_text(folder: &str, basic: bool, next: &str) -> String {
    let folder = folder.trim_end_matches(['\\', '/']);
    if next.starts_with('/') {
        folder.replace('\\', "/")
    } else if basic {
        folder.replace('\\', "\\\\")
    } else {
        folder.to_string()
    }
}

fn placeholder(text: &str) -> Option<(usize, usize)> {
    let after = text.strip_prefix("<secret-")?;
    let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    (digits > 0 && after[digits..].starts_with('>'))
        .then(|| (after[..digits].parse().unwrap_or(0), 8 + digits + 1))
}

fn url_spans(text: &str) -> Vec<(usize, usize)> {
    let whole = text
        .find("://")
        .filter(|&at| at > 0 && text[..at].chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)));
    let mut out = Vec::new();
    for (at, _) in text.match_indices("://") {
        let from = at + 3;
        let end = if whole == Some(at) {
            text.len()
        } else {
            text[from..]
                .find(|c: char| c.is_whitespace() || "\"'<>`\\".contains(c))
                .map_or(text.len(), |n| from + n)
        };
        let url = &text[from..end];
        let host_end = url.find(['/', '?', '#']).unwrap_or(url.len());
        if let Some(user) = url[..host_end].rfind('@') {
            out.push((from, from + user));
        }
        let Some(q) = url.find('?') else {
            continue;
        };
        let query = url[q + 1..].split('#').next().unwrap_or("");
        let mut pos = from + q + 1;
        for kv in query.split('&') {
            if let Some(eq) = kv.find('=') {
                out.push((pos + eq + 1, pos + kv.len()));
            }
            pos += kv.len() + 1;
        }
    }
    out
}

const LOGIN_VALUE: &str = r#"[^\s"'`\\]"#;
const NOT_FILLED_IN: &str = r"(?!\{\{|<|\$[A-Za-z_({])";

// PRIVACY: login data written into free text, a script or a JSON body: the value after a header or key name, and a word that looks like a token after Bearer, Basic or Token.
fn login_spans(text: &str) -> Vec<(usize, usize)> {
    static RULES: LazyLock<[Regex; 4]> = LazyLock::new(|| {
        let r = |s: String| Regex::new(&s).expect("static login regex");
        let sep = r#"[\\"'`]*\s*[:=]\s*[\\"'`]*"#;
        let value = format!("{NOT_FILLED_IN}({LOGIN_VALUE}");
        [
            r(format!(r#"(?i)(?<![\p{{L}}\p{{N}}])(?:authorization|cookie){sep}(?:(?:bearer|basic|token|digest|negotiate|apikey)\s+)?{NOT_FILLED_IN}([^\s"'`\\][^"'`\\\r\n]*)"#)),
            r(format!(r"(?i)authorization{sep}digest\s+([^\r\n]+)")),
            r(format!(r"(?i)(?<![\p{{L}}\p{{N}}])(?:api|auth|access)?[-_ ]?(?:key|token|secret|signature){sep}{value}+)")),
            r(format!(r"(?i)(?<![\p{{L}}\p{{N}}])(bearer|basic|token|api[-_ ]?key)\s+{value}{{4,}})")),
        ]
    });
    let [header, digest, named, scheme] = &*RULES;
    let mut out: Vec<(usize, usize)> = Vec::new();
    for c in header.captures_iter(text).chain(digest.captures_iter(text)).chain(named.captures_iter(text)).flatten() {
        out.extend(c.get(1).map(|m| (m.start(), m.end())));
    }
    for c in scheme.captures_iter(text).flatten() {
        if let (Some(name), Some(m)) = (c.get(1), c.get(2))
            && (login_shaped(m.as_str()) || (name.as_str().eq_ignore_ascii_case("bearer") && !m.as_str().to_ascii_lowercase().starts_with("token")))
        {
            out.push((m.start(), m.end()));
        }
    }
    out
}

fn login_shaped(word: &str) -> bool {
    let word = word.trim_end_matches(['.', ':', '!', '?']);
    let upper_inside = word.chars().skip(1).any(char::is_uppercase) && word.chars().any(char::is_lowercase);
    upper_inside || word.contains(|c: char| c.is_ascii_digit() || "_~+/=".contains(c))
}

fn keep_escapes_whole(raw: &str, spans: &mut [(usize, usize)]) {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        for (s, e) in spans.iter_mut() {
            if *s == i + 1 {
                *s = i;
            }
            if *e == i + 1 {
                *e = i;
            }
        }
        i += 2;
    }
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

struct Ctx<'a> {
    held: Redacted,
    structure: bool,
    show_name: bool,
    text: Option<&'a dyn TextRedactor>,
}

impl Ctx<'_> {
    fn hold(&mut self, value: &str, quote: Quote) -> String {
        let plain = quote != Quote::Bare && !value.contains(['\\', '"', '\'', '\n']);
        let same = self.held.secrets.iter().find(|(n, v)| {
            v.as_str() == value
                && self.held.quotes.get(n).is_some_and(|&q| q == quote || (plain && q != Quote::Bare))
        });
        if let Some((n, _)) = same {
            return format!("<secret-{n}>");
        }
        let n = self.held.secrets.len() + 1;
        self.held.secrets.insert(n, value.to_string());
        self.held.quotes.insert(n, quote);
        format!("<secret-{n}>")
    }

    // PRIVACY: everything the text redactor finds is swapped for a numbered placeholder here, so no part of the message leaves the PC unchecked and nothing is lost in the answer.
    fn mask(&mut self, raw: &str, quote: Quote) -> String {
        let basic = quote == Quote::Basic;
        let mut held: Vec<(usize, usize)> = raw
            .match_indices("<secret-")
            .filter_map(|(at, _)| placeholder(&raw[at..]).map(|(_, len)| (at, at + len)))
            .collect();
        if self.structure {
            held.extend(url_spans(raw));
            held.extend(login_spans(raw));
        }
        if let Some(t) = self.text {
            held.extend(t.spans(raw));
        }
        let mut shown = Vec::new();
        if let Some(folder) = &self.held.folder {
            held.extend(raw.match_indices(USER_FOLDER).map(|(at, m)| (at, at + m.len())));
            for (s, e) in folder_spans(raw, folder) {
                let back = folder_text(folder, basic, &raw[e..]);
                if back.to_lowercase() == raw[s..e].to_lowercase() && !held.iter().any(|&(a, b)| a < e && b > s) {
                    shown.push((s, e));
                } else {
                    held.push((s, e));
                }
            }
        }
        if basic {
            keep_escapes_whole(raw, &mut held);
        }
        let mut all: Vec<(usize, usize, bool)> = merge(&held, raw.len()).into_iter().map(|(s, e)| (s, e, true)).collect();
        all.extend(shown.into_iter().map(|(s, e)| (s, e, false)));
        all.sort_unstable();
        let mut out = String::with_capacity(raw.len());
        let mut at = 0;
        for (s, e, hide) in all {
            out.push_str(&raw[at..s]);
            if hide {
                out.push_str(&self.hold(&raw[s..e], quote));
            } else {
                out.push_str(USER_FOLDER);
            }
            at = e;
        }
        out.push_str(&raw[at..]);
        out
    }

    fn secret_key(&self, key: &str) -> bool {
        self.text.is_some_and(|t| {
            let label = format!("{}: ", key.replace(['_', '-'], " "));
            t.spans(&format!("{label}x7Kq9")).iter().any(|&(_, e)| e > label.len())
        })
    }

    fn bare(&mut self, token: &str, key: Option<&str>) -> String {
        let found = self.text.is_some_and(|t| !t.spans(token).is_empty())
            || (!matches!(token, "true" | "false") && key.is_some_and(|k| self.secret_key(k)));
        if found { self.hold(token, Quote::Bare) } else { token.to_string() }
    }
}

fn last_key(key: &str) -> &str {
    key.rsplit('.').next().unwrap_or("").trim()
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

    fn value(&self, raw: &str, quote: Quote, ctx: &mut Ctx) -> String {
        let key = self.value_key.as_deref().unwrap_or("");
        let last = last_key(key);
        let whole = ctx.structure
            && (self.in_headers(key) || PATTERN_KEYS.contains(&last) || token_shaped(raw));
        if raw.trim().is_empty() || (ctx.show_name && key == "name" && self.table == "rule" && self.stack.is_empty()) {
            raw.to_string()
        } else if whole || ctx.secret_key(last) {
            ctx.hold(raw, quote)
        } else {
            ctx.mask(raw, quote)
        }
    }

    fn comment(&mut self, mut i: usize, ctx: &mut Ctx) -> usize {
        let from = i;
        while i < self.chars.len() && self.chars[i] != '\n' {
            i += 1;
        }
        let text: String = self.chars[from..i].iter().collect();
        self.out.push_str(&ctx.mask(&text, Quote::Literal));
        i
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
        let kind = if c == '"' { Quote::Basic } else { Quote::Literal };
        let shown = if self.expecting_key() {
            self.pending.push_str(&raw);
            ctx.mask(&raw, kind)
        } else {
            self.value(&raw, kind, ctx)
        };
        self.out.push_str(&quote);
        self.out.push_str(&shown);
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
                    i = self.comment(i, ctx);
                    continue;
                }
                '"' | '\'' => {
                    i = self.string(i, ctx);
                    continue;
                }
                '[' if self.stack.is_empty() && self.value_key.is_none() && self.pending.trim().is_empty() => {
                    let mut name = String::new();
                    while i < self.chars.len() && !matches!(self.chars[i], '\n' | '#') {
                        name.push(self.chars[i]);
                        i += 1;
                    }
                    self.out.push_str(&ctx.mask(&name, Quote::Literal));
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
                _ if is_bare(c) => {
                    let len = self.chars[i..].iter().take_while(|&&c| is_bare(c)).count();
                    let token: String = self.chars[i..i + len].iter().collect();
                    let shown = if self.expecting_key() {
                        self.pending.push_str(&token);
                        ctx.bare(&token, None)
                    } else {
                        ctx.bare(&token, self.value_key.as_deref().map(last_key))
                    };
                    self.out.push_str(&shown);
                    i += len;
                    continue;
                }
                _ => {}
            }
            self.out.push(c);
            i += 1;
        }
    }
}

fn is_bare(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_-.+:".contains(c)
}

pub fn redact_rule(rule: &str, folder: Option<&str>, text: Option<&dyn TextRedactor>) -> Redacted {
    redact_all("", rule, "", folder, true, false, text)
}

// PRIVACY: a rule goes to an MCP client with the placeholders of AI Rule Assist. The rule name stays, the client needs it and `gate_list` gives it anyway.
pub fn redact_for_mcp(rule: &str) -> Redacted {
    redact_all("", rule, "", user_folder().as_deref(), true, true, Some(&crate::ai::BasicTextRedactor))
}

pub fn has_placeholder(text: &str) -> bool {
    text.contains("<secret-")
}

pub fn has_broken_placeholder(text: &str) -> bool {
    text.match_indices("<secret-").any(|(at, _)| placeholder(&text[at..]).is_none())
}

pub const PLACEHOLDER_MARK: &str = "8170000000";

pub fn mark_of(n: usize) -> String {
    format!("{PLACEHOLDER_MARK}{:09}", n.min(999_999_999))
}

pub fn with_marks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("<secret-") {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let len = match placeholder(rest) {
            Some((n, len)) => {
                out.push_str(&mark_of(n));
                len
            }
            None => {
                out.push('<');
                1
            }
        };
        rest = &rest[len..];
    }
    out.push_str(rest);
    out
}

// PRIVACY: true only when every value put back is hidden again in the next `gate_get`, so a client cannot read a secret by moving its placeholder to a place that is shown.
pub fn stays_hidden(back: &Restored) -> bool {
    let red = redact_for_mcp(&back.text);
    let mut hidden: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    let mut rest = red.text.as_str();
    while let Some(c) = rest.chars().next() {
        let (shown, len) = if let Some((n, shown)) = placeholder(rest) {
            let Some(v) = red.secrets.get(&n) else {
                return false;
            };
            hidden.push((at, at + v.len()));
            (shown, v.len())
        } else if let Some(folder) = red.folder.as_deref()
            && rest.starts_with(USER_FOLDER)
        {
            let Some(len) = back.text.get(at..).and_then(|t| folder_len(t, folder)) else {
                return false;
            };
            hidden.push((at, at + len));
            (USER_FOLDER.len(), len)
        } else {
            (c.len_utf8(), c.len_utf8())
        };
        rest = &rest[shown..];
        at += len;
    }
    let hidden = merge(&hidden, back.text.len());
    at == back.text.len() && back.filled.iter().all(|&(s, e)| s == e || hidden.iter().any(|&(a, b)| a <= s && e <= b))
}

fn redact_all(
    name: &str,
    rule: &str,
    request: &str,
    folder: Option<&str>,
    structure: bool,
    show_name: bool,
    text: Option<&dyn TextRedactor>,
) -> Redacted {
    let folder = folder.filter(|f| [name, rule, request].iter().any(|t| !folder_spans(t, f).is_empty()));
    let mut ctx = Ctx {
        held: Redacted {
            folder: folder.map(str::to_string),
            ..Default::default()
        },
        structure,
        show_name,
        text,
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
    let in_rule = ctx.held.secrets.len();
    let name = ctx.mask(name, Quote::Literal);
    let request = ctx.mask(request, Quote::Literal);
    let mut red = ctx.held;
    red.text = scan.out;
    red.name = name;
    red.request = request;
    red.count = red.secrets.len();
    red.outside_rule = (in_rule + 1..=red.count).collect();
    red
}

pub fn redact_for_send(
    name: &str,
    rule: &str,
    request: &str,
    placeholders: bool,
    text: &dyn TextRedactor,
) -> Redacted {
    let folder = if placeholders { user_folder() } else { None };
    redact_all(name, rule, request, folder.as_deref(), placeholders, false, Some(text))
}

#[derive(Clone, Copy)]
enum Place {
    Plain,
    Comment,
    Text(&'static str),
}

impl Place {
    fn step(&mut self, rest: &str, c: char) -> usize {
        match *self {
            Place::Plain if c == '#' => *self = Place::Comment,
            Place::Plain => {
                if let Some(mark) = ["\"\"\"", "'''", "\"", "'"].into_iter().find(|m| rest.starts_with(m)) {
                    *self = Place::Text(mark);
                    return mark.len();
                }
            }
            Place::Comment if c == '\n' => *self = Place::Plain,
            Place::Comment => {}
            Place::Text(mark) => {
                if c == '\\' && self.is_basic() && rest[1..].starts_with(['\\', '"']) {
                    return 2;
                }
                if rest.starts_with(mark) {
                    *self = Place::Plain;
                    return mark.len();
                }
                if c == '\n' && mark.len() == 1 {
                    *self = Place::Plain;
                }
            }
        }
        c.len_utf8()
    }

    fn is_basic(self) -> bool {
        matches!(self, Place::Text(m) if m.starts_with('"'))
    }
}

fn requote(value: &str, from: Option<Quote>, to: Place) -> Cow<'_, str> {
    match (from, to) {
        (Some(Quote::Literal), Place::Text(mark)) if to.is_basic() => {
            let v = value.replace('\\', "\\\\").replace('"', "\\\"");
            Cow::Owned(if mark.len() == 1 { v.replace('\r', "\\r").replace('\n', "\\n") } else { v })
        }
        (Some(Quote::Basic), Place::Text(_)) if !to.is_basic() => {
            match serde_json::from_str::<String>(&format!("\"{value}\"")) {
                Ok(v) if !v.contains('\'') => Cow::Owned(v),
                _ => Cow::Borrowed(value),
            }
        }
        _ => Cow::Borrowed(value),
    }
}

pub fn restore(answer: &str, secrets: &BTreeMap<usize, String>) -> Restored {
    Redacted {
        secrets: secrets.clone(),
        ..Default::default()
    }
    .restore(answer)
}

impl Redacted {
    pub fn restore(&self, answer: &str) -> Restored {
        let mut out = String::with_capacity(answer.len());
        let mut used = BTreeSet::new();
        let mut invented = Vec::new();
        let mut filled = Vec::new();
        let mut place = Place::Plain;
        let mut rest = answer;
        while let Some(c) = rest.chars().next() {
            if let Some((n, len)) = placeholder(rest) {
                rest = &rest[len..];
                let Some(v) = self.secrets.get(&n) else {
                    if !invented.contains(&n) {
                        invented.push(n);
                    }
                    continue;
                };
                used.insert(n);
                let from = self.quotes.get(&n).copied();
                if from == Some(Quote::Bare)
                    && let Place::Text(mark) = place
                    && out.ends_with(mark)
                    && let Some(after) = rest.strip_prefix(mark)
                {
                    out.truncate(out.len() - mark.len());
                    rest = after;
                    place = Place::Plain;
                }
                let start = out.len();
                out.push_str(&requote(v, from, place));
                filled.push((start, out.len()));
            } else if let Some(folder) = &self.folder
                && let Some(after) = rest.strip_prefix(USER_FOLDER)
            {
                out.push_str(&folder_text(folder, place.is_basic(), after));
                rest = after;
            } else {
                let len = place.step(rest, c);
                out.push_str(&rest[..len]);
                rest = &rest[len..];
            }
        }
        let dropped = self
            .secrets
            .keys()
            .copied()
            .filter(|n| !used.contains(n) && !self.outside_rule.contains(n))
            .collect();
        Restored {
            text: out,
            dropped,
            invented,
            filled,
        }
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

pub fn user_message(red: &Redacted) -> String {
    format!(
        "Docs version: {}\nRule name: {}\n\nCurrent rule:\n{}\n\nRequest:\n{}",
        docs_version(),
        red.name,
        red.text,
        red.request
    )
}

pub fn system_text() -> String {
    format!("{SYSTEM_PROMPT}\n\n# Recall Gate docs\n\n{GATE_DOCS}")
}
