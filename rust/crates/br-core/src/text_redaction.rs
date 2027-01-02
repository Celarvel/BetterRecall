// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Sensitive text patterns shared by capture redaction and the last check before text leaves the PC.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::OnceLock;

use br_contracts::PrivacySettings;
use fancy_regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RedactionOptions {
    pub passwords: bool,
    pub cards: bool,
    pub ids: bool,
    pub birth_dates: bool,
    pub emails: bool,
    pub phones: bool,
    pub names: bool,
    pub addresses: bool,
}

impl RedactionOptions {
    pub const NONE: Self = Self {
        passwords: false,
        cards: false,
        ids: false,
        birth_dates: false,
        emails: false,
        phones: false,
        names: false,
        addresses: false,
    };

    pub const ALL: Self = Self {
        passwords: true,
        cards: true,
        ids: true,
        birth_dates: true,
        emails: true,
        phones: true,
        names: true,
        addresses: true,
    };

    pub fn from_privacy(p: &PrivacySettings) -> Self {
        Self {
            passwords: p.redact_passwords,
            cards: p.redact_cards,
            ids: p.redact_ids,
            birth_dates: p.redact_birth_dates,
            emails: p.redact_emails,
            phones: p.redact_phones,
            names: p.redact_names,
            addresses: p.redact_addresses,
        }
    }

    pub const fn any_text(self) -> bool {
        self.passwords
            || self.cards
            || self.ids
            || self.birth_dates
            || self.emails
            || self.phones
            || self.names
            || self.addresses
    }

    pub const fn entities(self) -> bool {
        self.names || self.addresses
    }

    // PRIVACY: Request NER whenever any text redaction option is enabled because NER also emits card, ID, email, phone, and password spans.
    pub const fn ner_wanted(self) -> bool {
        self.any_text()
    }
}

fn is_long_dash(c: char) -> bool {
    matches!(c, '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{FE58}' | '\u{FE63}' | '\u{FF0D}')
}

// PRIVACY: Text recognition reads some hyphens as longer dashes. Only a dash between two digits is changed, one character for one, so character positions stay valid. Hits in this text are only added to those in the original, so nothing is covered less.
fn plain_dashes(t: &str) -> Cow<'_, str> {
    if !t.contains(is_long_dash) {
        return Cow::Borrowed(t);
    }
    let chars: Vec<char> = t.chars().collect();
    let digit = |i: Option<usize>| i.and_then(|i| chars.get(i)).is_some_and(char::is_ascii_digit);
    Cow::Owned(
        chars
            .iter()
            .enumerate()
            .map(|(i, &c)| if is_long_dash(c) && digit(i.checked_sub(1)) && digit(Some(i + 1)) { '-' } else { c })
            .collect(),
    )
}

fn is_year_range(v: &str) -> bool {
    v.split_once('-').is_some_and(|(a, b)| {
        [a, b].iter().all(|y| y.len() == 4 && count_digits(y) == 4 && (y.starts_with("19") || y.starts_with("20")))
    })
}

// PRIVACY: the rules look for 0-9; the same number in Arabic, Persian, Hindi, Thai or full-width digits is compared as if it had those. One character stays one character.
pub fn ascii_digits(t: &str) -> std::borrow::Cow<'_, str> {
    const ZEROS: [u32; 14] = [
        0x0660, 0x06F0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6, 0x0D66, 0x0E50, 0x0ED0, 0xFF10,
    ];
    let digit = |c: char| ZEROS.iter().find_map(|z| (c as u32).checked_sub(*z).filter(|d| *d < 10));
    if t.is_ascii() || !t.chars().any(|c| digit(c).is_some()) {
        return t.into();
    }
    t.chars().map(|c| digit(c).and_then(|d| char::from_digit(d, 10)).unwrap_or(c)).collect::<String>().into()
}

pub fn string_spans(t: &str, o: RedactionOptions) -> Vec<(usize, usize)> {
    let drawn = t;
    let t = &*ascii_digits(t);
    if t.is_empty() {
        return Vec::new();
    }
    let pat = patterns();
    let c2b = char_byte_map(t);
    let mut out = Vec::new();
    let mut taken: Vec<(usize, usize)> = Vec::new();

    if o.cards {
        for m in pat.card_candidate.find_iter(t).flatten() {
            let base = byte_to_char(&c2b, m.start());
            for (off, len) in card_spans(m.as_str()) {
                let sp = (base + off, base + off + len);
                taken.push(sp);
                out.push(sp);
            }
        }
    }
    if o.ids {
        for m in pat.iban_candidate.find_iter(t).flatten() {
            if let Some(len) = iban_span(m.as_str()) {
                let base = byte_to_char(&c2b, m.start());
                let sp = (base, base + len);
                taken.push(sp);
                out.push(sp);
            }
        }
        for m in pat.iban_lost_digit.find_iter(t).flatten() {
            if let Some(len) = lost_digit_iban(m.as_str(), &t[m.end()..]) {
                let base = byte_to_char(&c2b, m.start());
                out.push((base, base + len));
            }
        }
        for m in pat.ssn.find_iter(t).flatten() {
            let sp = (byte_to_char(&c2b, m.start()), byte_to_char(&c2b, m.end()));
            taken.push(sp);
            out.push(sp);
        }
    }
    if o.passwords {
        for m in pat.secret_token.find_iter(t).flatten() {
            out.push((byte_to_char(&c2b, m.start()), byte_to_char(&c2b, m.end())));
        }
    }
    if o.emails {
        for m in pat.email.find_iter(t).flatten() {
            let sp = (byte_to_char(&c2b, m.start()), byte_to_char(&c2b, m.end()));
            taken.push(sp);
            out.push(sp);
        }
    }
    if o.phones {
        for m in pat.phone_candidate.find_iter(t).flatten() {
            let v = m.as_str().trim_end_matches([' ', '.', '-']);
            let d = count_digits(v);
            if !(9..=15).contains(&d) {
                continue;
            }
            let start_c = byte_to_char(&c2b, m.start());
            let end_c = start_c + v.chars().count();
            if taken.iter().any(|&(a, b)| a < end_c && start_c < b) {
                continue;
            }
            if pat.date_regexes().iter().any(|r| r.is_match(v).unwrap_or(false)) {
                continue;
            }
            // Text recognition can drop the space between a date and a time (01.04.202219:29). The minutes after the value tell it from a phone number.
            if pat.date_and_hour.is_match(v).unwrap_or(false)
                && pat.minutes_next.is_match(&t[m.start() + v.len()..]).unwrap_or(false)
            {
                continue;
            }
            let shaped = v.starts_with('+')
                || v.starts_with('(')
                || v.starts_with('0')
                || pat.nanp_phone.is_match(v).unwrap_or(false);
            if shaped || pat.phone_label.is_match(t).unwrap_or(false) {
                out.push((start_c, end_c));
            }
        }
    }
    let dashed = long_dash_spans(t, o);
    taken.extend_from_slice(&dashed);
    out.extend(dashed);
    if o.cards {
        out.extend(lost_digit_spans(t, &taken));
        out.extend(misread_digit_spans(t));
        out.extend(wrong_run_spans(t, &taken));
        let more = arabic_card_spans(drawn).into_iter().filter(|m| !out.iter().any(|s| s.0 <= m.0 && s.1 >= m.1));
        out.extend(more.collect::<Vec<_>>());
    }
    out
}

// PRIVACY: Text recognition takes Arabic and Persian digits for each other and drops or doubles some, and the groups of an Arabic number stand on the screen from right to left. The checksum of a card then fails, so the length and the groups alone decide here.
fn arabic_card_spans(t: &str) -> Vec<(usize, usize)> {
    let chars: Vec<char> = t.chars().collect();
    let is_arabic = |c: char| matches!(c, '\u{660}'..='\u{669}' | '\u{6f0}'..='\u{6f9}');
    let is_letter = |i: Option<usize>| i.and_then(|i| chars.get(i)).is_some_and(|c| matches!(c, '\u{620}'..='\u{64a}' | '\u{66e}'..='\u{6d3}'));
    let beside_digit = |i: usize| {
        let near = [i.checked_sub(1), Some(i + 1)];
        near.iter().any(|n| n.and_then(|n| chars.get(n)).is_some_and(|c| is_arabic(*c))) && !near.iter().any(|n| is_letter(*n))
    };
    let is_digit = |i: usize| {
        is_arabic(chars[i])
            || (matches!(chars[i], '\u{647}' | '\u{627}') && beside_digit(i))
            || matches!(chars[i], '\u{370}'..='\u{3ff}' | '\u{966}'..='\u{96f}')
            || (chars[i] == ')' && i > 0 && is_arabic(chars[i - 1]) && chars.get(i + 1).is_some_and(|c| is_arabic(*c)))
    };
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut runs: Vec<Vec<(usize, usize)>> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !is_digit(i) {
            i += 1;
            continue;
        }
        let from = i;
        while i < chars.len() && is_digit(i) {
            i += 1;
        }
        if groups.last().is_some_and(|g| from != g.1 + 1 || !matches!(chars[g.1], ' ' | '-' | '.')) {
            runs.push(std::mem::take(&mut groups));
        }
        groups.push((from, i));
    }
    runs.push(groups);
    let is_year = |g: &(usize, usize)| {
        g.1 - g.0 == 4 && matches!(&*ascii_digits(&chars[g.0..g.0 + 2].iter().collect::<String>()), "13" | "14" | "19" | "20")
    };
    let like_card = |g: &[(usize, usize)]| {
        let sizes: Vec<usize> = g.iter().map(|g| g.1 - g.0).collect();
        let same = sizes.iter().all(|s| *s == sizes[0]);
        (14..=18).contains(&sizes.iter().sum::<usize>())
            && (g.len() == 1 || (sizes.iter().all(|s| *s >= 3) && (!same || matches!(sizes[0], 4 | 8))))
            && !g.iter().all(is_year)
            && g.iter().flat_map(|g| &chars[g.0..g.1]).filter(|c| is_arabic(**c)).count() >= 10
    };
    let mut out = Vec::new();
    for run in runs {
        let mut a = 0;
        while a < run.len() {
            let last = (a + 1..=run.len()).rev().find(|b| like_card(&run[a..*b]));
            if let Some(b) = last {
                out.push((run[a].0, run[b - 1].1));
            }
            a = last.unwrap_or(a + 1);
        }
    }
    out
}

// PRIVACY: Text recognition reads digits in a card number as other signs, most often a zero as an O with a stroke, an O or an e, and a five as an S or a dollar sign. Four groups of four signs count as a card number if at least six are digits, or five when all others are read as fives, no later group is a dollar sign with three digits, because prices look like that, and the number is valid with the digits put back.
fn misread_digit_spans(t: &str) -> Vec<(usize, usize)> {
    let digit = |c: char| match c {
        '\u{f8}' | '\u{d8}' | 'O' | 'o' | 'e' | 'a' | '\u{df}' | '\u{20ac}' => '0',
        'l' => '1',
        's' | 'S' | '$' => '5',
        'g' => '9',
        _ => c,
    };
    if count_digits(t) < 5 {
        return Vec::new();
    }
    let read: String = t.chars().map(digit).collect();
    let c2b = char_byte_map(&read);
    let mut out = Vec::new();
    for m in patterns().card_groups.find_iter(&read).flatten() {
        let (s, e) = (byte_to_char(&c2b, m.start()), byte_to_char(&c2b, m.end()));
        let shown: Vec<char> = t.chars().skip(s).take(e - s).collect();
        let digits = shown.iter().filter(|c| c.is_ascii_digit()).count();
        let only_fives = shown.iter().all(|c| c.is_ascii_digit() || matches!(c, 's' | 'S' | '$' | ' ' | '-'));
        let prices = shown.windows(4).skip(1).any(|w| w[0] == '$' && w[1..].iter().all(char::is_ascii_digit));
        if !prices && (if only_fives { 5 } else { 6 }..16).contains(&digits) && split_card(&[m.as_str()]) {
            out.push((s, e));
        }
    }
    out
}

// PRIVACY: Text recognition can drop one of several equal digits in a row. Four groups of four digits with one digit missing count as a card number if repeating a digit of the short group gives a valid one. Only this shape is tried, because other numbers with 15 digits, such as device numbers, would pass too often.
fn lost_digit_spans(t: &str, taken: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let plain = plain_dashes(t);
    let mut c2b = Vec::new();
    let mut out = Vec::new();
    for m in patterns().card_candidate.find_iter(&plain).flatten() {
        let mut groups: Vec<(usize, usize)> = Vec::new();
        let mut at = m.start();
        for g in m.as_str().split([' ', '-']) {
            groups.push((at, at + g.len()));
            at += g.len() + 1;
        }
        let size = |g: &(usize, usize)| g.1 - g.0;
        let long = |g: &(usize, usize)| size(g) > 2;
        let first_long = groups.iter().position(long).unwrap_or(groups.len());
        let last_long = groups.iter().rposition(long).unwrap_or(0);
        for (i, w) in groups.windows(4).enumerate() {
            if first_long < i || last_long > i + 4 || groups.get(i + 4).is_some_and(|g| size(g) > 3) {
                continue;
            }
            let (from, to) = (w[0].0, w[3].1);
            let read = &plain[from..to];
            if !(lost_digit_card(read) || lost_run_card(read)) || in_longer_value(&plain, from, to, false) {
                continue;
            }
            if c2b.is_empty() {
                c2b = char_byte_map(&plain);
            }
            let (s, e) = (byte_to_char(&c2b, from), byte_to_char(&c2b, to));
            if !taken.iter().any(|&(a, b)| a < e && s < b) {
                out.push((s, e));
            }
        }
    }
    out
}

fn in_longer_value(t: &str, from: usize, to: usize, after_letter: bool) -> bool {
    let joins = |near: Option<char>, next: Option<char>| match near {
        Some('.' | ',') => next.is_some_and(|c| c.is_ascii_digit()),
        Some(c) => c.is_ascii_alphanumeric() || c == '_',
        None => false,
    };
    let mut before = t[..from].chars().rev();
    let mut after = t[to..].chars();
    (!after_letter && joins(before.next(), before.next())) || joins(after.next(), after.next())
}

fn lost_digit_card(read: &str) -> bool {
    if !read.is_ascii() || read.len() != 18 || read.contains(' ') == read.contains('-') {
        return false;
    }
    let mut at = 0;
    for g in read.split([' ', '-']) {
        if g.len() == 3 {
            return (at..at + 3).any(|i| split_card(&[&format!("{}{}", &read[..=i], &read[i..])]));
        }
        at += g.len() + 1;
    }
    false
}

// PRIVACY: In a long run of equal digits, such as 1111 1111 1111, two or three can be missing. Only a group whose outer digit goes on in the group beside it is filled up with that digit.
fn lost_run_card(read: &str) -> bool {
    if !read.is_ascii() || read.contains(' ') == read.contains('-') || !(16..=17).contains(&read.len()) {
        return false;
    }
    let groups: Vec<&str> = read.split([' ', '-']).collect();
    if groups.len() != 4 || groups.iter().any(|g| g.is_empty() || g.len() > 4) {
        return false;
    }
    let mut full = Vec::new();
    for (i, g) in groups.iter().enumerate() {
        let missing = 4 - g.len();
        let (first, last) = (&g[..1], &g[g.len() - 1..]);
        full.push(if missing == 0 {
            (*g).to_string()
        } else if groups.get(i + 1).is_some_and(|n| n.starts_with(last)) {
            format!("{g}{}", last.repeat(missing))
        } else if i > 0 && groups[i - 1].ends_with(first) {
            format!("{}{g}", first.repeat(missing))
        } else {
            return false;
        });
    }
    split_card(&[&full.join(" ")])
}

// PRIVACY: Small text such as 4111 1111 1111 1111 loses or gains several of its equal digits and also its spaces, and the last letter of a word in front can be read as one more digit. A number with a group of more than four digits counts as a card number if most of it is one long run of the same digit and the run, made longer or shorter, gives a valid number of 16 digits.
fn wrong_run_spans(t: &str, taken: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    if count_digits(t) < 8 {
        return out;
    }
    let plain = plain_dashes(t);
    let c2b = char_byte_map(&plain);
    for m in patterns().digit_groups.find_iter(&plain).flatten() {
        let mut groups: Vec<(usize, usize)> = Vec::new();
        let mut at = m.start();
        for g in m.as_str().split([' ', '-']) {
            groups.push((at, at + g.len()));
            at += g.len() + 1;
        }
        let long = |g: &(usize, usize)| g.1 - g.0 > 3;
        let first_long = groups.iter().position(long).unwrap_or(0);
        let last_long = groups.iter().rposition(long).unwrap_or(groups.len() - 1);
        let mut a = 0;
        while a <= first_long {
            let mut digits = String::new();
            let mut end = None;
            for (b, g) in groups.iter().enumerate().skip(a) {
                digits.push_str(&plain[g.0..g.1]);
                if digits.len() > MOST_RUN_DIGITS {
                    break;
                }
                let (from, to) = (groups[a].0, g.1);
                let after_letter = plain[..from].chars().next_back().is_some_and(char::is_alphabetic);
                let one_group = a == b;
                let joined = groups[a..=b].iter().any(|g| g.1 - g.0 > 4);
                let enough = b >= last_long && joined && (digits.len() >= 12 || (one_group && !after_letter));
                if enough && (wrong_run_card(&digits) || (after_letter && wrong_run_card(&digits[1..]))) && !in_longer_value(&plain, from, to, after_letter) {
                    end = Some((from, to));
                }
            }
            if let Some((from, to)) = end {
                let (s, e) = (byte_to_char(&c2b, from), byte_to_char(&c2b, to));
                if !taken.iter().any(|&(x, y)| x < e && s < y) {
                    out.push((s, e));
                }
                break;
            }
            a += 1;
        }
    }
    out
}

const MOST_RUN_DIGITS: usize = 19;

fn wrong_run_card(digits: &str) -> bool {
    let n = digits.len();
    if !(8..=18).contains(&n) {
        return false;
    }
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (i, c) in digits.bytes().enumerate() {
        match runs.last_mut() {
            Some(r) if digits.as_bytes()[r.0] == c => r.1 += 1,
            _ => runs.push((i, 1)),
        }
    }
    let in_runs: usize = runs.iter().filter(|r| r.1 >= 3).map(|r| r.1).sum();
    runs.iter().any(|&(at, len)| {
        let round = digits.as_bytes()[at] == b'0' && at + len == n;
        let one_run = !round && len >= 5 && len * 2 >= n && (n >= 12 || len + 1 >= n);
        let only_runs = len >= 3 && n.abs_diff(16) == 1 && in_runs + 1 >= n;
        let Some(want) = (len + 16).checked_sub(n).filter(|w| *w >= 3 && (one_run || only_runs)) else {
            return false;
        };
        let full = format!("{}{}{}", &digits[..at], digits[at..=at].repeat(want), &digits[at + len..]);
        is_card(&full) && !full.starts_with("20") && !full.starts_with("21")
    })
}

fn long_dash_spans(t: &str, o: RedactionOptions) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let Cow::Owned(plain) = plain_dashes(t) else {
        return out;
    };
    let pat = patterns();
    let c2b = char_byte_map(&plain);
    if o.cards {
        for m in pat.card_candidate.find_iter(&plain).flatten() {
            let base = byte_to_char(&c2b, m.start());
            for (off, len) in card_spans(m.as_str()) {
                let read = &plain[c2b[base + off]..c2b[base + off + len]];
                if !read.contains(' ') && split_card(&[read]) {
                    out.push((base + off, base + off + len));
                }
            }
        }
    }
    if o.ids {
        for m in pat.ssn.find_iter(&plain).flatten() {
            out.push((byte_to_char(&c2b, m.start()), byte_to_char(&c2b, m.end())));
        }
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelHits {
    pub spans: Vec<(usize, usize)>,
    pub next_all: bool,
    next_id: bool,
    next_dates: bool,
}

impl LabelHits {
    pub const fn wants_next(&self) -> bool {
        self.next_all || self.next_id || self.next_dates
    }

    pub fn next_spans(&self, next: &str) -> Vec<(usize, usize)> {
        let next = &*ascii_digits(next);
        let mut out = Vec::new();
        if self.next_all {
            out.push((0, next.chars().count()));
        }
        if self.next_id {
            out.extend(id_values_from(next, 0));
        }
        if self.next_dates {
            out.extend(dates(next, 0));
            if let Cow::Owned(plain) = plain_dashes(next) {
                out.extend(dates(&plain, 0));
            }
        }
        out
    }
}

pub const MIN_VALUE_CHARS: usize = 3;

pub fn value_spans(t: &str, value: &str) -> Vec<(usize, usize)> {
    let t = &*ascii_digits(t);
    let value = &*ascii_digits(value.trim());
    if value.chars().count() < MIN_VALUE_CHARS {
        return Vec::new();
    }
    let c2b = char_byte_map(t);
    t.match_indices(value)
        .filter(|&(at, m)| {
            let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
            !(word(t[..at].chars().next_back()) && word(m.chars().next()))
                && !(word(m.chars().next_back()) && word(t[at + m.len()..].chars().next()))
        })
        .map(|(at, m)| (byte_to_char(&c2b, at), byte_to_char(&c2b, at + m.len())))
        .collect()
}

pub fn has_birth_label(t: &str) -> bool {
    may_have_label(t) && matches!(patterns().birth_label.find(t), Ok(Some(_)))
}

pub fn label_spans(t: &str, o: RedactionOptions) -> LabelHits {
    let t = &*ascii_digits(t);
    let mut hits = LabelHits::default();
    if !may_have_label(t) {
        return hits;
    }
    let pat = patterns();
    let c2b = char_byte_map(t);
    let char_len = c2b.len() - 1;

    if o.passwords {
        for m in pat.password_label.find_iter(t).flatten() {
            let s = skip_separators(t, &c2b, byte_to_char(&c2b, m.end()));
            let rest = &t[c2b[s]..];
            let only_punct = pat.only_punct.is_match(rest.trim()).unwrap_or(false);
            let assigned = t[m.end()..]
                .trim_start()
                .starts_with([':', '=', '\u{FF1A}']);
            let starts_line = pat.only_punct.is_match(t[..m.start()].trim()).unwrap_or(false);
            let ends_line = rest.trim().is_empty();
            if (!only_punct && !assigned)
                || (only_punct && !starts_line && !(assigned && ends_line))
            {
                continue;
            }
            if !only_punct {
                hits.spans.push((s, char_len));
            } else if !rest.contains('?') {
                hits.next_all = true;
            }
        }
    }

    if o.ids {
        for m in pat.id_label.find_iter(t).flatten() {
            let s = skip_separators(t, &c2b, byte_to_char(&c2b, m.end()));
            let values = id_values_from(t, s);
            if !values.is_empty() {
                hits.spans.extend(values);
            } else if s >= char_len {
                hits.next_id = true;
            }
        }
    }

    if o.birth_dates
        && let Ok(Some(bm)) = pat.birth_label.find(t)
    {
        let near = |t: &str| {
            let found = dates(t, byte_to_char(&c2b, bm.end()));
            if found.is_empty() { dates(t, 0) } else { found }
        };
        let found = near(t);
        hits.next_dates = found.is_empty();
        hits.spans.extend(found);
        if let Cow::Owned(plain) = plain_dashes(t) {
            hits.spans.extend(near(&plain));
        }
    }
    hits
}

pub fn transcript_spans(t: &str, o: RedactionOptions) -> Vec<(usize, usize)> {
    let t = &*ascii_digits(t);
    let mut spans = string_spans(t, o);
    if t.is_empty() {
        return spans;
    }
    let pat = patterns();
    let c2b = char_byte_map(t);
    let char_len = c2b.len() - 1;
    if !may_have_label(t) {
        return merge(&spans, char_len);
    }
    let chars: Vec<char> = t.chars().collect();

    if o.passwords {
        for m in pat.password_label.find_iter(t).flatten() {
            let s = skip_separators(t, &c2b, byte_to_char(&c2b, m.end()));
            let e = sentence_end(&chars, s);
            if e > s {
                spans.push((s, e));
            }
        }
    }
    if o.ids {
        for m in pat.id_label.find_iter(t).flatten() {
            let label_end = byte_to_char(&c2b, m.end());
            let s = skip_separators(t, &c2b, label_end);
            if let Ok(Some(v)) = pat.id_value.find_from_pos(t, c2b[s]) {
                let vs = byte_to_char(&c2b, v.start());
                let ve = byte_to_char(&c2b, v.end());
                if vs.saturating_sub(label_end) <= 40 && count_digits(v.as_str()) >= 5 {
                    spans.push((vs, ve));
                }
            }
        }
    }
    if o.birth_dates
        && let Ok(Some(bm)) = pat.birth_label.find(t)
    {
        spans.extend(dates(t, byte_to_char(&c2b, bm.end())));
    }
    merge(&spans, char_len)
}

pub fn merge(spans: &[(usize, usize)], len: usize) -> Vec<(usize, usize)> {
    let mut sorted: Vec<(usize, usize)> = spans
        .iter()
        .map(|&(s, e)| (s.min(len), e.min(len)))
        .filter(|&(s, e)| e > s)
        .collect();
    sorted.sort_by_key(|&(s, _)| s);
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (s, e) in sorted {
        if let Some(last) = out.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
        } else {
            out.push((s, e));
        }
    }
    out
}

pub fn remove(text: &str, spans: &[(usize, usize)]) -> String {
    if spans.is_empty() {
        return text.trim().to_string();
    }
    let c2b = char_byte_map(text);
    let mut sb = String::with_capacity(text.len());
    let mut at = 0usize;
    for &(s, e) in spans {
        sb.push_str(&text[c2b[at]..c2b[s]]);
        sb.push(' ');
        at = e;
    }
    sb.push_str(&text[c2b[at]..]);
    patterns()
        .multi_space
        .replace_all(&sb, " ")
        .trim()
        .to_string()
}

pub fn card_span(candidate: &str) -> Option<(usize, usize)> {
    let candidate = &*ascii_digits(candidate);
    if is_card(candidate) {
        return Some((0, candidate.chars().count()));
    }
    let chars: Vec<char> = candidate.chars().collect();
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let s = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        groups.push((s, i));
    }
    let c2b = char_byte_map(candidate);
    let mut best: Option<(usize, usize)> = None;
    let mut best_digits = 0usize;
    for a in 0..groups.len() {
        let mut n = 0usize;
        for b in a..groups.len() {
            n += groups[b].1 - groups[b].0;
            if n > 19 {
                break;
            }
            if n < 13 || n <= best_digits || (a == 0 && b == groups.len() - 1) {
                continue;
            }
            let sub = &candidate[c2b[groups[a].0]..c2b[groups[b].1]];
            if is_card(sub) {
                best = Some((groups[a].0, groups[b].1 - groups[a].0));
                best_digits = n;
            }
        }
    }
    best
}

pub fn card_spans(candidate: &str) -> Vec<(usize, usize)> {
    let candidate = &*ascii_digits(candidate);
    let chars: Vec<char> = candidate.chars().collect();
    if chars.first().is_some_and(char::is_ascii_digit)
        && chars.last().is_some_and(char::is_ascii_digit)
        && is_card(candidate)
    {
        return vec![(0, chars.len())];
    }
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let s = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        groups.push((s, i));
    }
    let c2b = char_byte_map(candidate);
    let mut out = Vec::new();
    let mut a = 0;
    while a < groups.len() {
        let mut n = 0usize;
        let mut found: Option<usize> = None;
        for b in a..groups.len() {
            n += groups[b].1 - groups[b].0;
            if n > 19 {
                break;
            }
            if n >= 13 && is_card(&candidate[c2b[groups[a].0]..c2b[groups[b].1]]) {
                found = Some(b);
            }
        }
        match found {
            Some(b) => {
                out.push((groups[a].0, groups[b].1 - groups[a].0));
                a = b + 1;
            }
            None => a += 1,
        }
    }
    out
}

pub fn luhn(digits: &str) -> bool {
    let bytes = digits.as_bytes();
    let mut sum = 0i32;
    let mut dbl = false;
    for &ch in bytes.iter().rev() {
        let mut d = (ch - b'0') as i32;
        if dbl {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
        dbl = !dbl;
    }
    sum % 10 == 0
}

pub fn iban_span(candidate: &str) -> Option<usize> {
    let bytes = candidate.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let cc = std::str::from_utf8(&bytes[..2]).ok()?;
    if !iban_countries().contains(cc) {
        return None;
    }
    for end in (1..=bytes.len()).rev() {
        if bytes[end - 1] == b' ' || (end < bytes.len() && bytes[end] != b' ') {
            continue;
        }
        let compact: String = candidate[..end].chars().filter(|&c| c != ' ').collect();
        if compact.len() < 15 {
            return None;
        }
        if compact.len() > 34 {
            continue;
        }
        if mod97(&compact) == 1 {
            return Some(end);
        }
    }
    None
}

// PRIVACY: Text recognition can drop a digit of an IBAN, and then the check number says nothing. The country, its length minus one, the groups of four and, where the country has no letters in it, only digits are left to go by.
fn lost_digit_iban(candidate: &str, rest: &str) -> Option<usize> {
    let &(_, want, letters) = IBAN_SHAPES.iter().find(|s| candidate.starts_with(s.0))?;
    let bytes = candidate.as_bytes();
    let mut n = 0;
    let mut cuts = Vec::new();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b' ' {
            cuts.push(n);
            continue;
        }
        n += 1;
        if n < want - 1 {
            continue;
        }
        let end = i + 1;
        let next = bytes.get(end).copied().or_else(|| rest.bytes().next());
        if next.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return None;
        }
        let digits = count_digits(&candidate[..end]);
        let enough = if letters { digits * 2 >= n } else { digits + 2 == n };
        let whole = cuts.iter().take_while(|&&c| c % 4 == 0).count();
        let grouped = cuts[whole..].iter().all(|&c| c % 4 == 3);
        return (enough && grouped).then_some(end);
    }
    None
}

fn id_values_from(t: &str, from_char: usize) -> Vec<(usize, usize)> {
    let find = |t: &str| {
        let c2b = char_byte_map(t);
        let m = patterns().id_value.find_from_pos(t, c2b[from_char]).ok().flatten()?;
        let at = (byte_to_char(&c2b, m.start()), byte_to_char(&c2b, m.end()));
        (count_digits(m.as_str()) >= 5).then_some((at, is_year_range(m.as_str())))
    };
    let mut out: Vec<(usize, usize)> = find(t).map(|v| v.0).into_iter().collect();
    if let Cow::Owned(plain) = plain_dashes(t) {
        out.extend(find(&plain).filter(|v| !v.1).map(|v| v.0));
    }
    out
}

pub fn dates(t: &str, from_char: usize) -> Vec<(usize, usize)> {
    let t = &*ascii_digits(t);
    let pat = patterns();
    let c2b = char_byte_map(t);
    let mut out = Vec::new();
    for r in pat.date_regexes() {
        for m in r.find_iter(t).flatten() {
            let s = byte_to_char(&c2b, m.start());
            if s >= from_char {
                out.push((s, byte_to_char(&c2b, m.end())));
            }
        }
    }
    out
}

pub fn char_byte_map(s: &str) -> Vec<usize> {
    let mut v: Vec<usize> = s.char_indices().map(|(b, _)| b).collect();
    v.push(s.len());
    v
}

pub fn byte_to_char(c2b: &[usize], byte_idx: usize) -> usize {
    c2b.binary_search(&byte_idx)
        .unwrap_or_else(|pos| pos.min(c2b.len().saturating_sub(1)))
}

fn skip_separators(t: &str, c2b: &[usize], mut i: usize) -> usize {
    let char_len = c2b.len() - 1;
    while i < char_len {
        let ch = t[c2b[i]..].chars().next().unwrap_or('\0');
        if ch.is_whitespace() || matches!(ch, ':' | '=' | '：' | '-' | '–' | '.' | '#') {
            i += 1;
        } else {
            break;
        }
    }
    i
}

fn sentence_end(chars: &[char], i: usize) -> usize {
    for k in i..chars.len() {
        if matches!(chars[k], '.' | '!' | '?')
            && (k + 1 == chars.len() || chars[k + 1].is_whitespace())
        {
            return k + 1;
        }
    }
    chars.len()
}

pub fn count_digits(s: &str) -> usize {
    s.bytes().filter(u8::is_ascii_digit).count()
}

fn is_card(s: &str) -> bool {
    let digits: String = s.chars().filter(char::is_ascii_digit).collect();
    let b = digits.as_bytes();
    (13..=19).contains(&b.len())
        && ((b'2'..=b'6').contains(&b[0])
            || digits.starts_with("9704")
            || digits.starts_with("9792"))
        && luhn(&digits)
}

pub fn card_part(t: &str) -> Option<usize> {
    let t = &*ascii_digits(t);
    let t = t.trim();
    let n = count_digits(t);
    (n >= 3 && t.chars().all(|c| c.is_ascii_digit() || matches!(c, ' ' | '-'))).then_some(n)
}

pub fn split_card(parts: &[&str]) -> bool {
    let sizes: Option<Vec<usize>> = parts
        .iter()
        .flat_map(|p| p.split([' ', '-']).filter(|g| !g.is_empty()))
        .map(card_part)
        .collect();
    let grouped = sizes.is_some_and(|s| {
        matches!(
            s.as_slice(),
            [4, 4, 4, 4] | [4, 4, 4, 4, 3] | [4, 6, 5] | [8, 8] | [4, 6, 4] | [6, 13]
        )
    });
    let digits: String = ascii_digits(&parts.concat()).chars().filter(char::is_ascii_digit).collect();
    grouped && is_card(&digits) && !digits.starts_with("20") && !digits.starts_with("21")
}

fn mod97(iban: &str) -> i32 {
    let mut r = 0i32;
    let split = iban.char_indices().nth(4).map_or(iban.len(), |(i, _)| i);
    for ch in iban[split..].chars().chain(iban[..split].chars()) {
        if ch.is_ascii_digit() {
            r = (r * 10 + (ch as i32 - '0' as i32)) % 97;
        } else if ch.is_ascii_uppercase() {
            let v = ch as i32 - 'A' as i32 + 10;
            r = (r * 100 + v) % 97;
        } else {
            return -1;
        }
    }
    r
}

const IBAN_SHAPES: &[(&str, usize, bool)] = &[
    ("AD", 24, true), ("AE", 23, false), ("AL", 28, true), ("AT", 20, false), ("AZ", 28, true),
    ("BA", 20, false), ("BE", 16, false), ("BG", 22, true), ("BH", 22, true), ("BI", 27, false),
    ("BR", 29, true), ("BY", 28, true), ("CH", 21, true), ("CR", 22, false), ("CY", 28, true),
    ("CZ", 24, false), ("DE", 22, false), ("DJ", 27, false), ("DK", 18, false), ("DO", 28, true),
    ("EE", 20, false), ("EG", 29, false), ("ES", 24, false), ("FI", 18, false), ("FK", 18, true),
    ("FO", 18, false), ("FR", 27, true), ("GB", 22, true), ("GE", 22, true), ("GI", 23, true),
    ("GL", 18, false), ("GR", 27, true), ("GT", 28, true), ("HN", 28, true), ("HR", 21, false),
    ("HU", 28, false), ("IE", 22, true), ("IL", 23, false), ("IQ", 23, true), ("IS", 26, false),
    ("IT", 27, true), ("JO", 30, true), ("KW", 30, true), ("KZ", 20, true), ("LB", 28, true),
    ("LC", 32, true), ("LI", 21, true), ("LT", 20, false), ("LU", 20, true), ("LV", 21, true),
    ("LY", 25, false), ("MC", 27, true), ("MD", 24, true), ("ME", 22, false), ("MK", 19, true),
    ("MN", 20, false), ("MR", 27, false), ("MT", 31, true), ("MU", 30, true), ("NI", 28, true),
    ("NL", 18, true), ("NO", 15, false), ("OM", 23, true), ("PK", 24, true), ("PL", 28, false),
    ("PS", 29, true), ("PT", 25, false), ("QA", 29, true), ("RO", 24, true), ("RS", 22, false),
    ("RU", 33, true), ("SA", 24, true), ("SC", 31, true), ("SD", 18, false), ("SE", 24, false),
    ("SI", 19, false), ("SK", 24, false), ("SM", 27, true), ("SO", 23, false), ("ST", 25, false),
    ("SV", 28, true), ("TL", 23, false), ("TN", 24, false), ("TR", 26, true), ("UA", 29, true),
    ("VA", 22, false), ("VG", 24, true), ("XK", 20, false), ("YE", 30, true),
];

fn iban_countries() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "AD", "AE", "AL", "AT", "AZ", "BA", "BE", "BG", "BH", "BI", "BR", "BY", "CH", "CR",
            "CY", "CZ", "DE", "DJ", "DK", "DO", "EE", "EG", "ES", "FI", "FK", "FO", "FR", "GB",
            "GE", "GI", "GL", "GR", "GT", "HN", "HR", "HU", "IE", "IL", "IQ", "IS", "IT", "JO",
            "KW", "KZ", "LB", "LC", "LI", "LT", "LU", "LV", "LY", "MC", "MD", "ME", "MK", "MN",
            "MR", "MT", "MU", "NI", "NL", "NO", "OM", "PK", "PL", "PS", "PT", "QA", "RO", "RS",
            "RU", "SA", "SC", "SD", "SE", "SI", "SK", "SM", "SO", "ST", "SV", "TL", "TN", "TR",
            "UA", "VA", "VG", "XK", "YE",
        ]
        .into_iter()
        .collect()
    })
}

struct Patterns {
    card_candidate: Regex,
    card_groups: Regex,
    digit_groups: Regex,
    iban_candidate: Regex,
    iban_lost_digit: Regex,
    ssn: Regex,
    email: Regex,
    phone_candidate: Regex,
    nanp_phone: Regex,
    secret_token: Regex,
    password_label: Regex,
    id_label: Regex,
    id_value: Regex,
    birth_label: Regex,
    any_label: Regex,
    phone_label: Regex,
    date_numeric: Regex,
    date_iso: Regex,
    date_and_hour: Regex,
    minutes_next: Regex,
    date_day_month: Regex,
    date_month_day: Regex,
    date_cjk: Regex,
    date_vi: Regex,
    multi_space: Regex,
    only_punct: Regex,
}

impl Patterns {
    fn date_regexes(&self) -> [&Regex; 6] {
        [
            &self.date_numeric,
            &self.date_iso,
            &self.date_day_month,
            &self.date_month_day,
            &self.date_cjk,
            &self.date_vi,
        ]
    }
}

const PASSWORD_LABEL: &str = r"(?i)(?<![\p{L}\p{N}])(?:password|passwort|passwd|pwd|passcode|pass phrase|passphrase|pin code|pin(?=\s*[:=：])|m[ậa]t kh[ẩa]u|kennwort|mot de passe|contrase[ñn]a|senha|wachtwoord|has[łl]o|пароль|parola|l[öo]senord|adgangskode|passord|salasana|heslo|jelsz[óo]|κωδικός|[şs]ifre|api[ _\-]?key|secret key|client secret|access token|auth token|api token|bearer|private key|recovery (?:code|phrase|key)|seed phrase|mnemonic|one-time code|verification code|otp|cvv|cvc|cvv2|security code|m[ãa] otp|m[ãa] x[áa]c (?:nh[ậa]n|th[ựu]c))(?![\p{L}\p{N}])|パスワード|暗証番号|密码|密碼|口令|비밀번호|암호|รหัสผ่าน|كلمة (?:المرور|السر)|סיסמה|पासवर्ड";
const ID_LABEL: &str = r"(?i)(?<![\p{L}\p{N}])(?:ssn|social security(?: number| no\.?)?|national (?:id|insurance)(?: number| no\.?)?|id (?:number|no\.?|card)|identity (?:card|number)|passport(?: number| no\.?)?|driver'?s licen[cs]e(?: number)?|driving licen[cs]e|tax id|taxpayer id(?:entification number)?|cccd|cmnd|c[ăa]n c[ưu][ớo]c(?: c[ôo]ng d[âa]n)?|s[ốo] đ[ịi]nh danh|m[ãa] s[ốo] thu[ếe]|personalausweis(?:nummer)?|ausweisnummer|steuer-?id|steuernummer|sozialversicherungsnummer|num[ée]ro de s[ée]curit[ée] sociale|dni|nie|nif|cpf|codice fiscale|pesel|bsn|burgerservicenummer|personnummer|cpr|henkil[öo]tunnus|aadhaar|nric|mykad)(?![\p{L}\p{N}])|身份证(?:号码?)?|身份證(?:號碼?)?|マイナンバー|個人番号|주민등록번호|여권번호|เลขประจำตัวประชาชน";
const BIRTH_LABEL: &str = r"(?i)(?<![\p{L}\p{N}])(?:date of birth|birth ?date|birthday|born|dob|d\.o\.b\.?|ng[àa]y sinh|sinh ng[àa]y|geburtsdatum|geboren|geb\.|date de naissance|n[ée]e? le|fecha de nacimiento|data de nascimento|data di nascita|дата рождения|data urodzenia|geboortedatum|f[öo]delsedatum|f[øo]dselsdato|syntym[äa]aika|datum narozen[íi]|sz[üu]let[ée]si (?:id[őo]|d[áa]tum)|do[ğg]um tarihi)(?![\p{L}\p{N}])|生年月日|出生日期|出生年月|生日|생년월일|วันเกิด|تاريخ الميلاد|תאריך לידה|जन्म तिथि";

fn any_label_pattern() -> String {
    [PASSWORD_LABEL, ID_LABEL, BIRTH_LABEL]
        .map(|p| {
            p.replace(r"(?<![\p{L}\p{N}])", "")
                .replace(r"(?![\p{L}\p{N}])", "")
                .replace(r"(?=\s*[:=：])", "")
        })
        .join("|")
}

// PRIVACY: looser than the three label patterns, so a line it rejects has no label; an error counts as a match.
fn may_have_label(t: &str) -> bool {
    patterns().any_label.is_match(t).unwrap_or(true)
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| {
        let r = |s: &str| Regex::new(s).expect("static redactor regex");
        Patterns {
            card_candidate: r(r"(?<!\d)\d(?:[ \-]?\d){12,}(?!\d)"),
            digit_groups: r(r"(?<!\d)\d(?:[ \-]?\d){7,}(?!\d)"),
            card_groups: r(r"(?<![\w.,\-])\d{4}([ \-])\d{4}\1\d{4}\1\d{4}(?![\w\-])"),
            iban_candidate: r(r"(?<![A-Za-z0-9])[A-Z]{2}\d{2}(?:[ ]?[A-Z0-9]){11,32}"),
            iban_lost_digit: r(r"(?<![A-Za-z0-9])[A-Z]{2}\d(?:[ ]?[A-Z0-9]){11,32}"),
            ssn: r(r"(?<!\d)\d{3}-\d{2}-\d{4}(?!\d)"),
            email: r(r"[\p{L}\p{N}._%+\-]+@[\p{L}\p{N}\-]+(?:\.[\p{L}\p{N}\-]+)*\.\p{L}{2,}"),
            phone_candidate: r(r"(?<![\p{L}\p{N}])(?:\+|00)?\(?\d[\d ().\-]{6,}\d(?![\p{L}\p{N}])"),
            nanp_phone: r(r"^\(?\d{3}\)?[ .\-]\d{3}[ .\-]\d{4}$"),
            secret_token: r(r"(?:sk-[A-Za-z0-9_\-]{20,}|gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,}|xox[abprs]-[A-Za-z0-9\-]{10,}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_\-]{35}|eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,})"),
            password_label: r(PASSWORD_LABEL),
            id_label: r(ID_LABEL),
            id_value: r(r"(?i)[A-Z0-9](?:[A-Z0-9.\-/]|(?<=\d) (?=\d)){3,}[A-Z0-9]"),
            birth_label: r(BIRTH_LABEL),
            any_label: r(&any_label_pattern()),
            phone_label: r(r"(?i)(?<![\p{L}\p{N}])(?:phone|tel|telephone|mobile|cell|fax|đi[ệe]n tho[ạa]i|s[đd]t|đt|telefon|t[ée]l[ée]phone|tel[ée]fono|telefone|телефон|電話|电话|手机|전화|휴대폰)(?![\p{L}\p{N}])"),
            date_numeric: r(r"(?<!\d)\d{1,2}[./\-]\d{1,2}[./\-](?:\d{4}|\d{2})(?!\d)"),
            date_iso: r(r"(?<!\d)\d{4}[./\-]\d{1,2}[./\-]\d{1,2}(?!\d)"),
            date_and_hour: r(r"^(?:(?:(?:0?[1-9]|[12]\d|3[01])([.\-])(?:0?[1-9]|1[0-2])|(?:0?[1-9]|1[0-2])([.\-])(?:0?[1-9]|[12]\d|3[01]))(?:\1|\2)(?:19|20)\d{2}|(?:19|20)\d{2}([.\-])(?:0?[1-9]|1[0-2])\3(?:0[1-9]|[12]\d|3[01]))(?:[01]?\d|2[0-3])$"),
            minutes_next: r(r"^:[0-5]\d(?!\d)"),
            date_day_month: r(r"(?<!\d)\d{1,2}\.?\s+\p{L}{3,12}\.?,?\s+\d{4}(?!\d)"),
            date_month_day: r(r"(?<![\p{L}])\p{L}{3,12}\.?\s+\d{1,2}(?:st|nd|rd|th)?,?\s+\d{4}(?!\d)"),
            date_cjk: r(r"\d{4}\s*[年년]\s*\d{1,2}\s*[月월]\s*\d{1,2}\s*[日일]"),
            date_vi: r(r"(?i)(?:ng[àa]y\s+)?\d{1,2}\s+th[áa]ng\s+\d{1,2},?\s+(?:n[ăa]m\s+)?\d{4}"),
            multi_space: r(r" {2,}"),
            only_punct: r(r"^\p{P}*$"),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quick_label_check_never_misses_a_label_k12() {
        let _why = br_testwhy::why!("0.8.0 K12: one plain pattern decides whether the three label patterns run at all; if it misses a label, the password, id or birth date after it stays readable");
        let labels = [
            "password", "Passwort", "PWD", "pass phrase", "pin code", "PIN:", "pin :", "mật khẩu", "MAT KHAU", "Kennwort",
            "mot de passe", "contraseña", "senha", "hasło", "ПАРОЛЬ", "lösenord", "jelszó", "Κωδικός", "şifre", "api-key",
            "API key", "secret key", "recovery phrase", "OTP", "cvv2", "mã xác nhận", "パスワード", "密码", "비밀번호", "รหัสผ่าน",
            "كلمة المرور", "סיסמה", "पासवर्ड", "SSN", "social security number", "national id", "ID no.", "identity card",
            "passport", "driver's license", "tax id", "CCCD", "căn cước công dân", "số định danh", "Personalausweis",
            "steuer-id", "numéro de sécurité sociale", "DNI", "codice fiscale", "henkilötunnus", "身份证号码", "マイナンバー",
            "주민등록번호", "date of birth", "Birthdate", "born", "DOB", "d.o.b.", "ngày sinh", "geb.", "née le",
            "дата рождения", "födelsedatum", "születési idő", "doğum tarihi", "生年月日", "생년월일", "วันเกิด", "जन्म तिथि",
        ];
        let p = patterns();
        for l in labels {
            for line in [l.to_string(), format!("Your {l} 12345678"), format!("({l}) x"), format!("x: {l}")] {
                let strict = [&p.password_label, &p.id_label, &p.birth_label]
                    .iter()
                    .any(|r| r.is_match(&line).unwrap());
                assert!(strict, "sample is no label: {line}");
                assert!(may_have_label(&line), "missed: {line}");
            }
        }
        assert!(!may_have_label("Quarterly report, 3 windows open at 12:45"));
        assert!(!any_label_pattern().contains("(?<") && !any_label_pattern().contains("(?="), "no look-around left");
    }
}
