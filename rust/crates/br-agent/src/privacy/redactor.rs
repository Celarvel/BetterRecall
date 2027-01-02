// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Sensitive text and pixel-box redaction over OCR lines (`Privacy\Redactor.cs`).

use br_contracts::OcrLine;
use br_contracts::text_places::{LinePlace, TextPlaces};
use br_core::text_redaction::{self, ascii_digits, char_byte_map, count_digits};

use crate::privacy::text_blocks::TextBlocks;

pub use br_core::text_redaction::RedactionOptions;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PixelBox {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl PixelBox {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn right(self) -> i32 {
        self.x + self.w
    }

    pub const fn bottom(self) -> i32 {
        self.y + self.h
    }

    pub const fn area(self) -> i64 {
        let w = if self.w > 0 { self.w as i64 } else { 0 };
        let h = if self.h > 0 { self.h as i64 } else { 0 };
        w * h
    }

    pub fn overlap(self, other: Self) -> i64 {
        let w = self.right().min(other.right()) - self.x.max(other.x);
        let h = self.bottom().min(other.bottom()) - self.y.max(other.y);
        if w > 0 && h > 0 {
            (w as i64) * (h as i64)
        } else {
            0
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactionResult {
    pub boxes: Vec<PixelBox>,
    pub text: String,
    pub title: String,
    pub spans: usize,
    pub places: Vec<LinePlace>,
}

impl RedactionResult {
    pub fn places_on(&self, width: i32, height: i32) -> Vec<u8> {
        TextPlaces { width, height, lines: self.places.clone() }.encode()
    }
}

pub struct Redactor;

fn utf16_offset_to_char_index(chars: &[char], utf16_offset: usize) -> usize {
    let mut current_u16 = 0usize;
    for (char_idx, &c) in chars.iter().enumerate() {
        if current_u16 >= utf16_offset {
            return char_idx;
        }
        current_u16 += c.len_utf16();
    }
    chars.len()
}

impl Redactor {
    pub const PAD: i32 = 2;
    const REACH_LEFT_SPACE: i32 = 35;
    const REACH_RIGHT_SPACE: i32 = 10;
    const REACH_GLYPH: i32 = 50;
    const REACH_LEFT_LEAST: i32 = 25;
    const REACH_RIGHT_LEAST: i32 = 10;

    pub fn apply(
        lines: &[OcrLine],
        secret_fields: &[PixelBox],
        o: RedactionOptions,
        title: &str,
    ) -> RedactionResult {
        let ordered = Self::reading_order(lines);
        let mut spans: Vec<Vec<(usize, usize)>> = vec![Vec::new(); ordered.len()];
        let birth_near = Self::birth_label_near(&ordered, o);
        let mut after_label = vec![false; ordered.len()];

        for i in 0..ordered.len() {
            let l = &ordered[i];
            let t = l.text.as_str();
            let c2b = char_byte_map(t);
            let char_len = c2b.len() - 1;

            spans[i].extend(Self::string_spans(t, o));

            let hits = text_redaction::label_spans(t, o);
            if hits.wants_next()
                && let Some(j) = Self::following(&ordered, i)
            {
                spans[j].extend(hits.next_spans(&ordered[j].text));
                after_label[j] |= hits.next_all;
            }
            spans[i].extend(hits.spans);

            if o.ner_wanted()
                && let Some(ref ents) = l.entities
            {
                let chars: Vec<char> = t.chars().collect();
                for e in ents {
                    if e.label == "birthDate" && !birth_near[i] {
                        continue;
                    }
                    let u16_start = e.start.max(0) as usize;
                    let u16_end = (e.start.saturating_add(e.length)).max(0) as usize;
                    let s_char = utf16_offset_to_char_index(&chars, u16_start).min(char_len);
                    let en_char = utf16_offset_to_char_index(&chars, u16_end).clamp(s_char, char_len);
                    let mut s = s_char;
                    let mut en = en_char;
                    while s < en && chars[s].is_whitespace() {
                        s += 1;
                    }
                    while en > s && chars[en - 1].is_whitespace() {
                        en -= 1;
                    }
                    if en > s {
                        spans[i].extend(entity_spans(t, &c2b, s, en, &e.label, o));
                    }
                }
            }

            if o.passwords {
                for &f in secret_fields {
                    for c in 0..char_len {
                        if let Some(cb) = char_box(l, c, char_len)
                            && f.overlap(cb) * 2 >= cb.area()
                            && cb.area() > 0
                        {
                            spans[i].push((c, c + 1));
                        }
                    }
                }
            }
        }

        if o.cards {
            for (from, to) in Self::split_cards(&ordered) {
                for k in from..to {
                    spans[k].push((0, ordered[k].text.chars().count()));
                }
            }
        }

        let mut boxes = Vec::new();
        // PRIVACY: Always mask UIA secret-field boxes in pixels even when OCR detected no text inside them.
        if o.passwords {
            boxes.extend(secret_fields.iter().copied().filter(|f| f.w > 0 && f.h > 0));
        }
        let mut kept: Vec<String> = Vec::with_capacity(ordered.len());
        let mut shown = Vec::with_capacity(ordered.len());
        let mut hidden: Vec<String> = Vec::new();
        let mut count = 0usize;
        for (i, l) in ordered.iter().enumerate() {
            let char_len = l.text.chars().count();
            let merged = Self::merge(&spans[i], char_len);
            count += merged.len();
            for &(s, e) in &merged {
                boxes.push(Self::span_box(l, s, e));
            }
            let c2b = char_byte_map(&l.text);
            if !after_label[i] {
                hidden.extend(merged.iter().map(|&(s, e)| l.text[c2b[s]..c2b[e]].to_string()));
            }
            let icon = (0, usize::try_from(l.icon_chars).unwrap_or(0).min(char_len));
            let left_out = if icon.1 == 0 { merged } else { Self::merge(&[&merged[..], &[icon]].concat(), char_len) };
            kept.push(Self::remove(&l.text, &left_out));
            shown.push(left_out);
        }
        let mut places = Vec::new();
        let text = TextBlocks::order(&ordered)
            .into_iter()
            .map(|b| {
                let mut block = String::new();
                for i in b.into_iter().filter(|i| !kept[*i].is_empty()) {
                    if !block.is_empty() {
                        block.push('\n');
                    }
                    block.push_str(&kept[i]);
                    places.push(place_of(&ordered[i], &kept[i], &shown[i]));
                }
                block
            })
            .filter(|b| !b.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");

        // PRIVACY: Redact window titles too so secrets in browser tabs or document titles do not leak into capture metadata; a value removed from the text is also removed from the title.
        let title_char_len = title.chars().count();
        let mut title_spans = Self::string_spans(title, o);
        title_spans.extend(text_redaction::label_spans(title, o).spans);
        title_spans.extend(hidden.iter().flat_map(|v| text_redaction::value_spans(title, v)));
        let title_spans = Self::merge(&title_spans, title_char_len);
        let redacted_title = Self::remove(title, &title_spans);
        RedactionResult {
            boxes,
            text,
            title: redacted_title,
            spans: count + title_spans.len(),
            places,
        }
    }

    pub fn string_spans(t: &str, o: RedactionOptions) -> Vec<(usize, usize)> {
        text_redaction::string_spans(t, o)
    }

    pub fn transcript_spans(t: &str, o: RedactionOptions) -> Vec<(usize, usize)> {
        text_redaction::transcript_spans(t, o)
    }

    pub fn merge(spans: &[(usize, usize)], len: usize) -> Vec<(usize, usize)> {
        text_redaction::merge(spans, len)
    }

    pub fn remove(text: &str, spans: &[(usize, usize)]) -> String {
        text_redaction::remove(text, spans)
    }

    pub fn card_span(candidate: &str) -> Option<(usize, usize)> {
        text_redaction::card_span(candidate)
    }

    pub fn card_spans(candidate: &str) -> Vec<(usize, usize)> {
        text_redaction::card_spans(candidate)
    }

    pub fn luhn(digits: &str) -> bool {
        text_redaction::luhn(digits)
    }

    pub fn iban_span(candidate: &str) -> Option<usize> {
        text_redaction::iban_span(candidate)
    }

    pub fn dates(t: &str, from_char: usize) -> Vec<(usize, usize)> {
        text_redaction::dates(t, from_char)
    }

    pub fn regex_entity_kinds(lines: &[OcrLine]) -> Vec<&'static str> {
        const KINDS: [(&str, RedactionOptions); 3] = [
            ("email", RedactionOptions { emails: true, ..RedactionOptions::NONE }),
            ("phone", RedactionOptions { phones: true, ..RedactionOptions::NONE }),
            ("card", RedactionOptions { cards: true, ..RedactionOptions::NONE }),
        ];
        KINDS
            .iter()
            .filter(|(_, o)| lines.iter().any(|l| !Self::string_spans(&l.text, *o).is_empty()))
            .map(|(k, _)| *k)
            .collect()
    }

    pub fn reading_order(lines: &[OcrLine]) -> Vec<OcrLine> {
        let mut by_y: Vec<OcrLine> = lines.to_vec();
        by_y.sort_by(|a, b| {
            let ca = a.y as f64 + a.h as f64 / 2.0;
            let cb = b.y as f64 + b.h as f64 / 2.0;
            ca.total_cmp(&cb)
        });
        let mut rows: Vec<Vec<OcrLine>> = Vec::new();
        for l in by_y {
            let c = l.y as f64 + l.h as f64 / 2.0;
            let fits_last = rows.last().is_some_and(|row| {
                let avg = row.iter().map(|r| r.y as f64 + r.h as f64 / 2.0).sum::<f64>()
                    / row.len() as f64;
                let min_h = row.iter().map(|r| r.h).min().unwrap_or(0) as f64;
                (c - avg).abs() <= (min_h / 2.0).max(4.0)
            });
            if fits_last {
                if let Some(row) = rows.last_mut() {
                    row.push(l);
                }
            } else {
                rows.push(vec![l]);
            }
        }
        let mut out = Vec::with_capacity(lines.len());
        for mut row in rows {
            row.sort_by_key(|l| l.x);
            out.extend(row);
        }
        out
    }

    // PRIVACY: a card number typed into separate boxes or printed on two rows is read as several lines, so neighbouring digit-only lines are joined before the card check.
    fn split_cards(ordered: &[OcrLine]) -> Vec<(usize, usize)> {
        let near = |a: &OcrLine, b: &OcrLine| {
            let overlap = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
            let same_row = overlap * 2 >= a.h.min(b.h)
                && b.x >= a.x + a.w - 2
                && b.x - (a.x + a.w) <= 12 * a.h;
            let gap = b.y - (a.y + a.h);
            same_row || (overlap * 2 < a.h.min(b.h) && gap <= 2 * a.h)
        };
        let mut out = Vec::new();
        let mut i = 0;
        while i < ordered.len() {
            let mut digits = 0;
            let mut parts: Vec<&str> = Vec::new();
            let mut end = None;
            for k in i..ordered.len() {
                let Some(n) = text_redaction::card_part(&ordered[k].text) else {
                    break;
                };
                digits += n;
                if digits > 19 || (k > i && !near(&ordered[k - 1], &ordered[k])) {
                    break;
                }
                parts.push(&ordered[k].text);
                if parts.len() > 1 && text_redaction::split_card(&parts) {
                    end = Some(k + 1);
                }
            }
            match end {
                Some(e) => {
                    out.push((i, e));
                    i = e;
                }
                None => i += 1,
            }
        }
        out
    }

    fn birth_label_near(ordered: &[OcrLine], o: RedactionOptions) -> Vec<bool> {
        let mut near = vec![false; ordered.len()];
        if !o.birth_dates {
            return near;
        }
        for (i, l) in ordered.iter().enumerate() {
            if text_redaction::has_birth_label(&l.text) {
                near[i] = true;
                if let Some(j) = Self::following(ordered, i) {
                    near[j] = true;
                }
            }
        }
        near
    }

    pub fn following(lines: &[OcrLine], i: usize) -> Option<usize> {
        let a = &lines[i];
        let mut best: Option<usize> = None;
        let mut best_d = f64::MAX;
        for (j, b) in lines.iter().enumerate() {
            if j == i {
                continue;
            }
            let vo = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
            if vo * 2 >= a.h.min(b.h)
                && b.x >= a.x + a.w - 2
                && b.x - (a.x + a.w) <= 12 * a.h
            {
                let d = (b.x - (a.x + a.w)) as f64;
                if d < best_d {
                    best_d = d;
                    best = Some(j);
                }
            }
        }
        if best.is_some() {
            return best;
        }
        for (j, b) in lines.iter().enumerate() {
            if j == i {
                continue;
            }
            let gap = b.y - (a.y + a.h);
            let below = b.y + b.h / 2 > a.y + a.h && gap <= 2 * a.h;
            let aligned = (b.x - a.x).abs() <= 4 * a.h
                || (a.x + a.w).min(b.x + b.w) > a.x.max(b.x);
            if below && aligned {
                let d = gap.max(0) as f64 * 4.0 + (b.x - a.x).abs() as f64;
                if d < best_d {
                    best_d = d;
                    best = Some(j);
                }
            }
        }
        best
    }

    // PRIVACY: Fail closed to the full OCR line width when per-character cuts are absent or mismatched, and pad all sides by PAD px. Text recognition reports characters late, so each side reaches a share (percent) of the line height towards the neighbour character's far cut, which is late too, so a least share always applies.
    pub fn span_box(l: &OcrLine, s: usize, e: usize) -> PixelBox {
        let mut x0 = l.x;
        let mut x1 = l.x + l.w;
        let char_len = l.text.chars().count();
        if !l.edges.is_empty() {
            if l.edges.len() == char_len && e > s && e <= char_len {
                let reach = (l.h.max(0) * Self::REACH_GLYPH.max(Self::REACH_LEFT_SPACE).max(Self::REACH_RIGHT_SPACE) + 99) / 100;
                let span = &l.edges[s..e];
                x0 = span.iter().map(|b| b[0]).min().unwrap_or(x0) - reach;
                x1 = span.iter().map(|b| b[1]).max().unwrap_or(x1) + reach;
            }
        } else if let Some(cuts) = cuts_by_char(l)
            && e > s
            && e <= char_len
        {
            x0 = cuts[s].min(cuts[e]);
            x1 = cuts[s].max(cuts[e]);
            let before = s.checked_sub(1).map(|i| (i, cuts[i]));
            let after = cuts.get(e + 1).map(|&c| (e, c));
            let (left, right) = if cuts[s] <= cuts[e] { (before, after) } else { (after, before) };
            let reach = |share: i32| (l.h.max(0) * share + 99) / 100;
            let share = |i: usize, space: i32| {
                if l.text.chars().nth(i).is_some_and(char::is_whitespace) { space } else { Self::REACH_GLYPH }
            };
            if let Some((i, far)) = left {
                let near = x0;
                x0 = far.max(near - reach(share(i, Self::REACH_LEFT_SPACE))).min(near - reach(Self::REACH_LEFT_LEAST));
            }
            if let Some((i, far)) = right {
                let near = x1;
                x1 = far.min(near + reach(share(i, Self::REACH_RIGHT_SPACE))).max(near + reach(Self::REACH_RIGHT_LEAST));
            }
        }
        PixelBox::new(
            x0 - Self::PAD,
            l.y - Self::PAD,
            (x1 - x0).max(1) + 2 * Self::PAD,
            l.h + 2 * Self::PAD,
        )
    }

}

fn entity_spans(
    line: &str,
    c2b: &[usize],
    s: usize,
    e: usize,
    label: &str,
    o: RedactionOptions,
) -> Vec<(usize, usize)> {
    let char_len = c2b.len().saturating_sub(1);
    let a = s.min(char_len);
    let b = e.clamp(a, char_len);
    if b <= a {
        return Vec::new();
    }
    let Some(&start_b) = c2b.get(a) else {
        return Vec::new();
    };
    let Some(&end_b) = c2b.get(b) else {
        return Vec::new();
    };
    let span = &line[start_b..end_b];
    match label {
        "person" if o.names => vec![(a, b)],
        "address" | "location" if o.addresses => vec![(a, b)],
        "password" if o.passwords => vec![(a, b)],
        "card" if o.cards => Redactor::card_spans(span)
            .into_iter()
            .map(|(off, len)| (a + off, a + off + len))
            .collect(),
        "iban" if o.ids => {
            let lead = span.chars().take_while(|c| c.is_whitespace()).count();
            let trimmed = span.trim_start();
            Redactor::iban_span(&ascii_digits(trimmed))
                .map(|len| vec![(a + lead, a + lead + len)])
                .unwrap_or_default()
        }
        "id" if o.ids => {
            if count_digits(&ascii_digits(span)) >= 4 {
                vec![(a, b)]
            } else {
                Vec::new()
            }
        }
        "birthDate" if o.birth_dates => Redactor::dates(span, 0)
            .into_iter()
            .map(|(ds, de)| (a + ds, a + de))
            .collect(),
        "email" if o.emails => {
            if span.contains(['@', '＠']) {
                vec![(a, b)]
            } else {
                Vec::new()
            }
        }
        "phone" if o.phones => {
            if !(9..=15).contains(&count_digits(&ascii_digits(span))) {
                return Vec::new();
            }
            let pre_b = c2b.get(a.saturating_sub(3)).copied().unwrap_or(0);
            let prefix = line[pre_b..start_b].trim_end();
            let is_order_number = ["#", "№", "N°", "n°", "Nº"]
                .iter()
                .any(|p| prefix.ends_with(p));
            if is_order_number {
                Vec::new()
            } else {
                vec![(a, b)]
            }
        }
        _ => Vec::new(),
    }
}

// PRIVACY: only the places of characters that stay in the saved text; a hidden part leaves a gap, not its characters.
fn place_of(l: &OcrLine, kept: &str, hidden: &[(usize, usize)]) -> LinePlace {
    let all: Vec<char> = l.text.chars().collect();
    let mut left = (0..all.len()).filter(|i| !hidden.iter().any(|&(s, e)| (s..e).contains(i))).peekable();
    let mut chars = Vec::new();
    let mut end = l.x;
    for k in kept.chars() {
        let mut at = None;
        while let Some(&i) = left.peek() {
            let space = all[i].is_whitespace();
            if k == ' ' && !space {
                break;
            }
            left.next();
            if all[i] == k || space && k == ' ' {
                at = Some(i);
                break;
            }
        }
        match at.map(|i| char_box(l, i, all.len())) {
            Some(Some(b)) => {
                chars.push([b.x, b.x + b.w]);
                end = b.x + b.w;
            }
            Some(None) => return LinePlace { x: l.x, y: l.y, w: l.w, h: l.h, chars: Vec::new() },
            None => chars.push([end, end]),
        }
    }
    LinePlace { x: l.x, y: l.y, w: l.w, h: l.h, chars }
}

fn char_box(l: &OcrLine, c: usize, char_len: usize) -> Option<PixelBox> {
    if c >= char_len {
        return None;
    }
    if !l.edges.is_empty() {
        let &[a, b] = l.edges.get(c).filter(|_| l.edges.len() == char_len)?;
        return Some(PixelBox::new(a, l.y, (b - a).max(1), l.h));
    }
    let cuts = cuts_by_char(l)?;
    let (a, b) = (cuts[c].min(cuts[c + 1]), cuts[c].max(cuts[c + 1]));
    Some(PixelBox::new(a, l.y, (b - a).max(1), l.h))
}

fn cuts_by_char(l: &OcrLine) -> Option<std::borrow::Cow<'_, [i32]>> {
    let char_len = l.text.chars().count();
    if l.cuts.len() == char_len + 1 {
        return Some(std::borrow::Cow::Borrowed(&l.cuts));
    }
    if l.cuts.len() != l.text.encode_utf16().count() + 1 {
        return None;
    }
    let mut out = Vec::with_capacity(char_len + 1);
    let mut u = 0usize;
    for ch in l.text.chars() {
        out.push(l.cuts[u]);
        u += ch.len_utf16();
    }
    out.push(l.cuts[u]);
    Some(std::borrow::Cow::Owned(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_entity_gate_drops_order_number_prefixes() {
        let _why = br_testwhy::why!("documented: phone NER validation rejects numbers preceded by # or No. order-number prefixes (8653ab5, agents.md 3.2)");
        let mut phones = RedactionOptions::NONE;
        phones.phones = true;

        for line in [
            "#0912345678",
            "Order # 0912345678",
            "№0912345678",
            "N° 0912345678",
            "n°0912345678",
            "Nº 0912345678",
        ] {
            let c2b = char_byte_map(line);
            let start = line.chars().count() - 10;
            let end = line.chars().count();
            assert!(
                entity_spans(line, &c2b, start, end, "phone", phones).is_empty(),
                "expected order number dropped for: {line}"
            );
        }

        let plain = "0912 345 678";
        let c2b = char_byte_map(plain);
        assert_eq!(
            vec![(0, plain.chars().count())],
            entity_spans(plain, &c2b, 0, plain.chars().count(), "phone", phones)
        );
    }
}
