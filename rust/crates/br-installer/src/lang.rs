// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Setup's language: English source strings are the catalog keys, silent runs stay English.

use std::collections::HashMap;
use std::fmt::Display;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use br_contracts::languages::{LANGUAGES, supported_code};
use windows::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};

pub(crate) const CATALOGS: [&str; 9] = [
    include_str!("../locales/ja.json"),
    include_str!("../locales/ko.json"),
    include_str!("../locales/de.json"),
    include_str!("../locales/zh-CN.json"),
    include_str!("../locales/es.json"),
    include_str!("../locales/fr.json"),
    include_str!("../locales/pt-BR.json"),
    include_str!("../locales/vi.json"),
    include_str!("../locales/ru.json"),
];

const ENGLISH_WORDING: &str = include_str!("../locales/en.json");

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static LOADED: [OnceLock<HashMap<String, String>>; 9] = [const { OnceLock::new() }; 9];

pub fn current() -> usize {
    CURRENT.load(Ordering::Relaxed)
}

pub fn set_current(index: usize) {
    CURRENT.store(index.min(LANGUAGES.len() - 1), Ordering::Relaxed);
}

pub fn index_of(code: &str) -> usize {
    LANGUAGES.iter().position(|(c, _)| *c == code).unwrap_or(0)
}

pub fn t(en: &str) -> &str {
    static WORDING: OnceLock<HashMap<String, String>> = OnceLock::new();
    let (texts, json) = match current().checked_sub(1) {
        Some(slot) => (&LOADED[slot], CATALOGS[slot]),
        None => (&WORDING, ENGLISH_WORDING),
    };
    texts
        .get_or_init(|| serde_json::from_str(json).unwrap_or_default())
        .get(en)
        .map_or(en, String::as_str)
}

pub fn tf(en: &str, args: &[&dyn Display]) -> String {
    let mut out = String::new();
    let mut rest = t(en);
    while let Some(open) = rest.find('{') {
        let arg = rest[open + 1..]
            .find('}')
            .and_then(|len| Some((len, args.get(rest[open + 1..open + 1 + len].parse::<usize>().ok()?)?)));
        match arg {
            Some((len, value)) => {
                out.push_str(&rest[..open]);
                out.push_str(&value.to_string());
                rest = &rest[open + len + 2..];
            }
            None => {
                out.push_str(&rest[..=open]);
                rest = &rest[open + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

pub fn decimal(value: f64, places: usize) -> String {
    decimal_in(LANGUAGES[current()].0, value, places)
}

fn decimal_in(code: &str, value: f64, places: usize) -> String {
    let text = format!("{value:.places$}");
    match code {
        "de" | "es" | "fr" | "pt-BR" | "ru" | "vi" => text.replace('.', ","),
        _ => text,
    }
}

fn system_code() -> &'static str {
    let mut buf = [0u16; 85];
    // SAFETY: GetUserDefaultUILanguage has no preconditions and buf is a live buffer of the documented maximum locale name length.
    let n = unsafe { LCIDToLocaleName(u32::from(GetUserDefaultUILanguage()), Some(&mut buf), 0) };
    let len = usize::try_from(n).unwrap_or(0).saturating_sub(1);
    supported_code(&String::from_utf16_lossy(&buf[..len]))
}

pub fn initial_code(home: &Path) -> &'static str {
    let saved = crate::wizard::fluent::read_prefs(home).language;
    LANGUAGES
        .iter()
        .find(|(c, _)| *c == saved)
        .map_or_else(system_code, |(c, _)| c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_use_the_decimal_mark_of_the_language() {
        let _why = br_testwhy::why!("sandbox F8: the German Setup showed '1.0 GB' and '13.1 MB' with a dot");
        for (code, want) in [
            ("en", "13.1"), ("ja", "13.1"), ("ko", "13.1"), ("zh-CN", "13.1"),
            ("de", "13,1"), ("es", "13,1"), ("fr", "13,1"), ("pt-BR", "13,1"), ("ru", "13,1"), ("vi", "13,1"),
        ] {
            assert_eq!(want, decimal_in(code, 13.1, 1), "{code}");
        }
        assert_eq!("2,00", decimal_in("de", 2.0, 2));
    }
}
