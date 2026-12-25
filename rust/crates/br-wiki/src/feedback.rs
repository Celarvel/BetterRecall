// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The words that lead to the page "Diagnostics & feedback" (`feedback_words.txt`), in every language of the app.

const WORDS: &str = include_str!("feedback_words.txt");
const MIN_TYPED: usize = 4;

const PLAIN: &[(&str, char)] = &[
    ("àáâãäåāăạảấầẩẫậắằẳẵặ", 'a'),
    ("èéêëēĕẹẻẽếềểễệ", 'e'),
    ("ìíîïīĩỉị", 'i'),
    ("òóôõöøōơọỏốồổỗộớờởỡợ", 'o'),
    ("ùúûüūũưụủứừửữự", 'u'),
    ("ýÿỳỵỷỹ", 'y'),
    ("ñ", 'n'),
    ("ç", 'c'),
    ("đ", 'd'),
    ("ё", 'е'),
];

fn fold(text: &str) -> String {
    let text: String = text
        .to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '\'' | '\u{2019}'))
        .map(|c| if c.is_alphanumeric() { PLAIN.iter().find(|(from, _)| from.contains(c)).map_or(c, |(_, to)| *to) } else { ' ' })
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn holds(query: &str, phrase: &str) -> bool {
    if !phrase.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || ('а'..='я').contains(&c)) {
        return query.contains(phrase);
    }
    format!(" {query} ").contains(&format!(" {phrase} "))
}

pub fn feedback_section(query: &str) -> Option<&'static str> {
    let query = fold(query);
    if query.is_empty() {
        return None;
    }
    let part = query.chars().count() >= MIN_TYPED;
    let mut started = None;
    for line in WORDS.lines() {
        let Some((head, phrases)) = line.split_once(':') else {
            continue;
        };
        let place = if head.starts_with("logs") { "feedback#logs-and-diagnostics" } else { "feedback" };
        for phrase in phrases.split(',').map(fold) {
            if phrase == query || (head.ends_with('+') && holds(&query, &phrase)) {
                return Some(place);
            }
            if part && phrase.starts_with(&query) {
                started = started.or(Some(place));
            }
        }
    }
    started
}
