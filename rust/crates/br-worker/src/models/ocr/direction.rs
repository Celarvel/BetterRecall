// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Reading order of right-to-left lines: BetterRecall OCR returns the characters as they stand on the
//! screen, from left to right, and this puts Arabic, Persian and Urdu back into the order they are read in.

use unicode_bidi::{BidiClass, BidiInfo, Level, bidi_class};

const MIRRORED: [(char, char); 6] = [('(', ')'), ('[', ']'), ('{', '}'), ('<', '>'), ('«', '»'), ('‹', '›')];

pub struct Reordered {
    pub text: String,
    /// For each character of `text`, its place in the line as it was read from left to right.
    pub from: Vec<usize>,
}

fn is_rtl(c: char) -> bool {
    matches!(bidi_class(c), BidiClass::R | BidiClass::AL)
}

fn is_ltr(c: char) -> bool {
    bidi_class(c) == BidiClass::L
}

fn is_digit(c: char) -> bool {
    matches!(bidi_class(c), BidiClass::EN | BidiClass::AN)
}

fn mirror(c: char) -> char {
    MIRRORED
        .iter()
        .find_map(|&(a, b)| if c == a { Some(b) } else if c == b { Some(a) } else { None })
        .unwrap_or(c)
}

fn on_screen(text: &str) -> Option<String> {
    let base = text.chars().find(|&c| is_rtl(c) || is_ltr(c));
    let level = if base.is_some_and(is_ltr) { Level::ltr() } else { Level::rtl() };
    let info = BidiInfo::new(text, Some(level));
    let [para] = info.paragraphs.as_slice() else {
        return None;
    };
    Some(info.reorder_line(para, para.range.clone()).into_owned())
}

fn by_levels(visual: &str, base: Level) -> Option<Reordered> {
    let info = BidiInfo::new(visual, Some(base));
    let [para] = info.paragraphs.as_slice() else {
        return None;
    };
    let levels = info.reordered_levels_per_char(para, para.range.clone());
    let chars: Vec<char> = visual.chars().collect();
    let from = BidiInfo::reorder_visual(&levels);
    let text = from.iter().map(|&i| if levels[i].is_rtl() { mirror(chars[i]) } else { chars[i] }).collect();
    Some(Reordered { text, from })
}

fn by_runs(visual: &str) -> Reordered {
    let chars: Vec<char> = visual.chars().collect();
    let mut runs: Vec<(usize, usize, bool)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let mut end = i + 1;
        let kept = is_ltr(chars[i]) || is_digit(chars[i]);
        if kept {
            let stop = chars[i..].iter().position(|&c| is_rtl(c)).map_or(chars.len(), |n| i + n);
            if chars[i..stop].iter().any(|&c| is_ltr(c)) {
                end = (i..stop).rev().find(|&k| is_ltr(chars[k]) || is_digit(chars[k])).map_or(end, |k| k + 1);
            } else {
                while end < stop
                    && (is_digit(chars[end])
                        || (bidi_class(chars[end]) == BidiClass::CS
                            && end + 1 < stop
                            && is_digit(chars[end + 1])))
                {
                    end += 1;
                }
            }
        }
        runs.push((i, end, kept));
        i = end;
    }
    let mut from = Vec::with_capacity(chars.len());
    let mut text = String::with_capacity(visual.len());
    for &(a, b, kept) in runs.iter().rev() {
        for (k, &c) in chars.iter().enumerate().take(b).skip(a) {
            from.push(k);
            text.push(if kept { c } else { mirror(c) });
        }
    }
    Reordered { text, from }
}

/// `None` for a line without right-to-left letters: it already is in reading order.
pub fn reading_order(visual: &str) -> Option<Reordered> {
    if !visual.chars().any(is_rtl) {
        return None;
    }
    let mut strong = visual.chars().filter(|&c| is_rtl(c) || is_ltr(c));
    let first = strong.next();
    let last = strong.next_back().or(first);
    let ltr = first.is_some_and(is_ltr) && last.is_some_and(is_ltr);
    let base = if ltr { Level::ltr() } else { Level::rtl() };
    let other = if ltr { Level::rtl() } else { Level::ltr() };
    let fits = |r: &Reordered| on_screen(&r.text).as_deref() == Some(visual);
    let main = by_levels(visual, base);
    if main.as_ref().is_some_and(fits) {
        return main;
    }
    [Some(by_runs(visual)), by_levels(visual, other)]
        .into_iter()
        .flatten()
        .find(fits)
        .or(main)
        .or_else(|| Some(by_runs(visual)))
}
