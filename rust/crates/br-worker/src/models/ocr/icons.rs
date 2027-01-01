// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Icons that the text model reads as characters. They are only marked: redaction still sees the whole line, and the
//! saved text leaves the marked characters out. One sign is never enough, because real letters can score low as well.

use br_contracts::OcrLine;

use crate::models::ocr::look_alikes;

const SIGNS: &str = "✓✗✔✘+%&$€£¥@#*?!→←↑↓/=<>\"'()[]{}|-.,:;~^_`\\•";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    Digit,
    Sign,
    Symbol,
    Latin,
    Greek,
    Cyrillic,
    EastAsian,
    Other(u32),
}

fn script(c: char) -> Script {
    let o = c as u32;
    match o {
        _ if c.is_ascii_digit() => Script::Digit,
        _ if SIGNS.contains(c) => Script::Sign,
        _ if !c.is_alphabetic() => Script::Symbol,
        0x41..=0x24f | 0x1e00..=0x1eff => Script::Latin,
        0x370..=0x3ff => Script::Greek,
        0x400..=0x52f => Script::Cyrillic,
        0x1100..=0x11ff | 0x3040..=0x31ff | 0x3400..=0x9fff | 0xac00..=0xd7ff | 0xff00..=0xffef => Script::EastAsian,
        _ => Script::Other(o >> 7),
    }
}

pub fn joined(text: &str, sure: &[f32], cuts: &[i32], h: i32) -> i32 {
    let chars: Vec<char> = text.chars().collect();
    if sure.len() != chars.len() || cuts.len() != chars.len() + 1 || h <= 0 {
        return 0;
    }
    let space = chars.iter().take(4).position(|c| *c == ' ');
    let n = match space {
        Some(0) => return 0,
        Some(n) => n,
        None => 1,
    };
    let next = n + usize::from(space.is_some());
    let Some(rest) = chars.get(next..).filter(|r| r.iter().filter(|c| c.is_alphabetic()).count() >= 3) else {
        return 0;
    };
    let low = sure[..n].iter().copied().fold(1.0, f32::min);
    let high = sure[next..].iter().sum::<f32>() / rest.len() as f32;
    if low >= 0.5 || high < 0.85 {
        return 0;
    }
    let wide = (cuts[n] - cuts[0]) as f32 / h as f32;
    let gap = (cuts[next] - cuts[n]) as f32 / h as f32;
    let foreign = chars[..n].iter().all(|c| {
        let s = script(*c);
        s == Script::Symbol || !matches!(s, Script::Digit | Script::Sign) && !rest.iter().any(|r| script(*r) == s)
    });
    let east = chars[..n].iter().any(|c| script(*c) == Script::EastAsian);
    let apart = !east && (gap >= 0.35 || wide >= 0.95) && (0.55..=1.6).contains(&wide);
    if foreign && (0.55..=1.6).contains(&wide) || apart { next as i32 } else { 0 }
}

pub fn mark_alone(lines: &mut [Option<OcrLine>]) {
    let used: Vec<Script> = lines
        .iter()
        .flatten()
        .filter(|l| l.text.chars().count() > 3)
        .flat_map(|l| l.text.chars().map(script))
        .fold(Vec::new(), |mut all, s| {
            if !all.contains(&s) {
                all.push(s);
            }
            all
        });
    let plain = |s: &Script| matches!(s, Script::Digit | Script::Sign | Script::Symbol);
    let known = used.iter().any(|s| !plain(s));
    let only_latin = used.contains(&Script::Latin) && !used.contains(&Script::Cyrillic) && !used.contains(&Script::Greek);
    for l in lines.iter_mut().flatten() {
        if only_latin
            && l.text.chars().count() <= 2
            && let Some(latin) = l.text.chars().map(look_alikes::to_latin).collect::<Option<String>>()
        {
            l.text = latin;
        }
        let read: Vec<Script> = l.text.chars().filter(|c| !c.is_whitespace()).map(script).collect();
        let shape = l.w as f32 / l.h.max(1) as f32;
        if read.is_empty() || read.len() > 2 || !(0.6..=1.6).contains(&shape) {
            continue;
        }
        let icon = l.confidence < 0.25
            || l.confidence < 0.9 && read.iter().all(plain) && read.contains(&Script::Symbol)
            || known && l.confidence < 0.6 && read.iter().any(|s| !plain(s) && !used.contains(s));
        if icon {
            l.icon_chars = l.text.chars().count() as i32;
        }
    }
}
