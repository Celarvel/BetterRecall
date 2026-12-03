// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! UI language (0.4.5): English source strings are the catalog keys. `tr("Search")` returns the
//! active language's text, or the English when a string has no translation. Catalogs live in
//! `locales/<code>.json` (one object, English -> translation) and are built into the binary.
//! The language comes from `ui.language` ("auto" = the Windows display language); dates, times
//! and numbers follow the Windows Regional Format whatever the language.

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{DateTime, Datelike, Local, NaiveDate, Timelike, Utc};
use gpui::{App, Font, FontFallbacks, FontFeatures, FontStyle, FontWeight, SharedString};

use crate::fluent::typography::FONT_TEXT;

/// `(code, name in that language)`. The order is the picker order after "Auto".
pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("de", "Deutsch"),
    ("zh-CN", "简体中文"),
    ("es", "Español"),
    ("fr", "Français"),
    ("pt-BR", "Português (Brasil)"),
    ("vi", "Tiếng Việt"),
    ("ru", "Русский"),
];

/// Catalog JSON per language, same order as `LANGUAGES` (English has none).
const CATALOGS: &[(&str, &str)] = &[
    ("ja", include_str!("../locales/ja.json")),
    ("ko", include_str!("../locales/ko.json")),
    ("de", include_str!("../locales/de.json")),
    ("zh-CN", include_str!("../locales/zh-CN.json")),
    ("es", include_str!("../locales/es.json")),
    ("fr", include_str!("../locales/fr.json")),
    ("pt-BR", include_str!("../locales/pt-BR.json")),
    ("vi", include_str!("../locales/vi.json")),
    ("ru", include_str!("../locales/ru.json")),
];

type Catalog = HashMap<&'static str, &'static str>;

static CURRENT: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Set inside [`in_english`]: `tr` returns the English text on this thread.
    static ENGLISH: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f` with English UI text on this thread (diagnostics copied into bug reports).
pub fn in_english<R>(f: impl FnOnce() -> R) -> R {
    let prev = ENGLISH.with(|e| e.replace(true));
    let r = f();
    ENGLISH.with(|e| e.set(prev));
    r
}

fn active() -> usize {
    if ENGLISH.with(Cell::get) { 0 } else { CURRENT.load(Ordering::Relaxed) }
}
static LOADED: OnceLock<Vec<OnceLock<Catalog>>> = OnceLock::new();

/// Parses one catalog. Strings are leaked once per language so `tr` can hand out `&'static str`.
pub fn parse_catalog(json: &str) -> Result<Catalog, String> {
    let map: HashMap<String, String> = serde_json::from_str(json).map_err(|e| e.to_string())?;
    Ok(map
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| (&*Box::leak(k.into_boxed_str()), &*Box::leak(v.into_boxed_str())))
        .collect())
}

fn catalog(index: usize) -> Option<&'static Catalog> {
    if index == 0 {
        return None;
    }
    let slots = LOADED.get_or_init(|| CATALOGS.iter().map(|_| OnceLock::new()).collect());
    let (_, json) = CATALOGS.get(index - 1)?;
    Some(slots[index - 1].get_or_init(|| parse_catalog(json).unwrap_or_default()))
}

/// The active language code ("en", "ja", ...).
pub fn current() -> &'static str {
    LANGUAGES[CURRENT.load(Ordering::Relaxed).min(LANGUAGES.len() - 1)].0
}

/// Sets the active language by code; unknown codes mean English. Returns true when it changed.
pub fn set_current(code: &str) -> bool {
    let idx = LANGUAGES.iter().position(|(c, _)| *c == code).unwrap_or(0);
    CURRENT.swap(idx, Ordering::Relaxed) != idx
}

/// Maps a Windows language tag (`ja-JP`, `zh-Hans-CN`, `pt-PT`) to a supported code, or English.
pub fn supported_code(tag: &str) -> &'static str {
    let t = tag.trim().replace('_', "-").to_ascii_lowercase();
    let base = t.split('-').next().unwrap_or("");
    match base {
        "ja" => "ja",
        "ko" => "ko",
        "de" => "de",
        "es" => "es",
        "fr" => "fr",
        "pt" => "pt-BR",
        "vi" => "vi",
        "ru" => "ru",
        // Simplified Chinese only: Traditional (zh-TW, zh-HK, zh-Hant) stays English.
        "zh" if t == "zh" || t.contains("hans") || t.ends_with("-cn") || t.ends_with("-sg") => "zh-CN",
        _ => "en",
    }
}

/// The code for a `ui.language` value: "auto" (or empty or unknown) follows Windows.
pub fn resolve(setting: &str) -> &'static str {
    match LANGUAGES.iter().find(|(c, _)| *c == setting) {
        Some((c, _)) => c,
        None => supported_code(&system_ui_language()),
    }
}

/// Applies `ui.language` and redraws every window when the language changed.
pub fn apply_language_setting(setting: &str, cx: &mut App) {
    if set_current(resolve(setting)) {
        cx.refresh_windows();
    }
}

/// Translates an English UI string. Unknown strings come back unchanged.
pub fn tr(en: &str) -> &str {
    match catalog(active()) {
        Some(c) => c.get(en).copied().unwrap_or(en),
        None => en,
    }
}

/// Fills `{0}`, `{1}`, ... after translating.
pub fn trf(en: &str, args: &[&dyn Display]) -> String {
    fill(tr(en), args)
}

/// Replaces `{n}` placeholders; `{{`/`}}` are not special here (catalog strings are plain text).
pub fn fill(template: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) if after[..close].chars().all(|c| c.is_ascii_digit()) && close > 0 => {
                let n: usize = after[..close].parse().unwrap_or(usize::MAX);
                match args.get(n) {
                    Some(a) => out.push_str(&a.to_string()),
                    None => out.push_str(&rest[open..open + close + 2]),
                }
                rest = &after[close + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Count text: `one` when n is 1 (e.g. "1 day"), else `other` with `{0}` = n in the Regional
/// Format grouping (e.g. "{0} days"). Russian also looks up `"<other>#one"` (21, 31, ...) and
/// `"<other>#few"` (2-4, 22-24, ...).
pub fn trn(n: i64, one: &str, other: &str) -> String {
    let shown = group_int(n);
    if n == 1 {
        return fill(tr(one), &[&shown]);
    }
    let form = match plural_category(current(), n) {
        Plural::One => lookup_variant(other, "#one"),
        Plural::Few => lookup_variant(other, "#few"),
        Plural::Other => None,
    };
    fill(form.unwrap_or_else(|| tr(other)), &[&shown])
}

#[cfg(test)]
/// The English key a catalog entry translates: `"{0} days#few"` -> `"{0} days"`.
pub fn base_key(k: &str) -> &str {
    k.strip_suffix("#one").or_else(|| k.strip_suffix("#few")).unwrap_or(k)
}

fn lookup_variant(other: &str, suffix: &str) -> Option<&'static str> {
    let c = catalog(active())?;
    c.get(format!("{other}{suffix}").as_str()).copied()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Plural {
    One,
    Few,
    Other,
}

pub fn plural_category(lang: &str, n: i64) -> Plural {
    if lang != "ru" {
        return if n == 1 { Plural::One } else { Plural::Other };
    }
    let (m10, m100) = (n.abs() % 10, n.abs() % 100);
    if m10 == 1 && m100 != 11 {
        Plural::One
    } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
        Plural::Few
    } else {
        Plural::Other
    }
}

// ---------------- Fonts ----------------

/// Fallback fonts for the active language: its own CJK face first, then the others, so text in
/// any script (search hits, window titles) still renders.
pub fn font_fallbacks() -> FontFallbacks {
    let cjk: &[&str] = match current() {
        "ja" => &["Yu Gothic UI", "Meiryo UI", "Microsoft YaHei UI", "Malgun Gothic"],
        "ko" => &["Malgun Gothic", "Yu Gothic UI", "Microsoft YaHei UI"],
        "zh-CN" => &["Microsoft YaHei UI", "Yu Gothic UI", "Malgun Gothic"],
        _ => &["Segoe UI", "Yu Gothic UI", "Microsoft YaHei UI", "Malgun Gothic"],
    };
    let rest = ["Nirmala UI", "Leelawadee UI", "Segoe UI Historic", "Segoe UI Symbol", "Segoe UI Emoji"];
    FontFallbacks::from_fonts(cjk.iter().chain(rest.iter()).map(|s| s.to_string()).collect())
}

/// The body font with the language's fallbacks; set on each window's root element.
pub fn ui_font() -> Font {
    Font {
        family: SharedString::new_static(FONT_TEXT),
        features: FontFeatures::default(),
        fallbacks: Some(font_fallbacks()),
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
        ..Default::default()
    }
}

// ---------------- Regional Format (dates, times, numbers) ----------------

/// Short date, Regional Format (`11/25/2026`, `25.11.2026`, `2026/11/25`).
pub fn short_date(d: NaiveDate) -> String {
    win::date(d, win::DateStyle::Short).unwrap_or_else(|| format!("{}/{}/{}", d.month(), d.day(), d.year()))
}

/// Long date, Regional Format (`Wednesday, November 25, 2026`).
pub fn long_date(d: NaiveDate) -> String {
    win::date(d, win::DateStyle::Long).unwrap_or_else(|| d.format("%A, %B %-d, %Y").to_string())
}

/// Month and year, Regional Format (`November 2026`).
pub fn month_year(d: NaiveDate) -> String {
    win::date(d, win::DateStyle::YearMonth).unwrap_or_else(|| d.format("%B %Y").to_string())
}

/// Time with seconds, Regional Format (`8:35:12 PM`, `20:35:12`).
pub fn long_time(h: u32, m: u32, s: u32) -> String {
    win::time_secs(h, m, s).unwrap_or_else(|| {
        let h12 = match h % 12 {
            0 => 12,
            v => v,
        };
        format!("{h12}:{m:02}:{s:02} {}", if h >= 12 { "PM" } else { "AM" })
    })
}

/// Short time without seconds, Regional Format (`8:35 PM`, `20:35`).
pub fn short_time(h: u32, m: u32) -> String {
    win::time(h, m).unwrap_or_else(|| {
        let h12 = match h % 12 {
            0 => 12,
            v => v,
        };
        format!("{h12}:{m:02} {}", if h >= 12 { "PM" } else { "AM" })
    })
}

/// Whether the Windows Regional Format uses a 12-hour clock (`short_time(13, 0)` has no "13").
pub fn uses_12_hour_clock() -> bool {
    !short_time(13, 0).contains("13")
}

pub fn local_short_date(ts: DateTime<Utc>) -> String {
    short_date(ts.with_timezone(&Local).date_naive())
}

pub fn local_short_time(ts: DateTime<Utc>) -> String {
    let l = ts.with_timezone(&Local);
    short_time(l.hour(), l.minute())
}

/// Long date + short time (`Saturday, November 28, 2026 7:10 PM`).
pub fn local_full_date_time(ts: DateTime<Utc>) -> String {
    let l = ts.with_timezone(&Local);
    format!("{} {}", long_date(l.date_naive()), short_time(l.hour(), l.minute()))
}

/// Short date + short time.
pub fn local_short_date_time(ts: DateTime<Utc>) -> String {
    let l = ts.with_timezone(&Local);
    format!("{} {}", short_date(l.date_naive()), short_time(l.hour(), l.minute()))
}

/// Weekday names for a calendar header, Sunday first, Regional Format (shortest form).
pub fn weekday_short_names() -> [String; 7] {
    win::weekday_names().unwrap_or_else(|| ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"].map(String::from))
}

/// Integer with the Regional Format digit grouping (`12,345`, `12.345`, `12 345`).
pub fn group_int(n: i64) -> String {
    let sep = win::thousand_sep().unwrap_or_else(|| ",".to_string());
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 * sep.len() + 1);
    if n < 0 {
        out.push('-');
    }
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (digits.len() - idx).is_multiple_of(3) {
            out.push_str(&sep);
        }
        out.push(ch);
    }
    out
}

/// Decimal number with `decimals` places and the Regional Format decimal mark.
pub fn decimal(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    match win::decimal_sep() {
        Some(d) if d != "." => s.replacen('.', &d, 1),
        _ => s,
    }
}

/// The Windows display language tag (`en-US`, `ja-JP`), empty when unknown.
pub fn system_ui_language() -> String {
    win::ui_language().unwrap_or_default()
}

#[cfg(all(windows, not(test)))]
mod win {
    use chrono::{Datelike, NaiveDate};
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::Globalization::{
        DATE_LONGDATE, DATE_SHORTDATE, DATE_YEARMONTH, ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx, GetLocaleInfoEx,
        GetTimeFormatEx, GetUserDefaultUILanguage, LCIDToLocaleName, LOCALE_SDECIMAL, LOCALE_SSHORTESTDAYNAME1,
        LOCALE_SSHORTESTDAYNAME7, LOCALE_STHOUSAND, TIME_NOSECONDS,
    };
    use windows::core::PCWSTR;

    pub enum DateStyle {
        Short,
        Long,
        YearMonth,
    }

    fn text(buf: &[u16], n: i32) -> Option<String> {
        if n <= 1 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..(n as usize - 1)]))
    }

    pub fn date(d: NaiveDate, style: DateStyle) -> Option<String> {
        let st = SYSTEMTIME {
            wYear: d.year() as u16,
            wMonth: d.month() as u16,
            wDay: d.day() as u16,
            wDayOfWeek: d.weekday().num_days_from_sunday() as u16,
            ..Default::default()
        };
        let flags: ENUM_DATE_FORMATS_FLAGS = match style {
            DateStyle::Short => DATE_SHORTDATE,
            DateStyle::Long => DATE_LONGDATE,
            DateStyle::YearMonth => DATE_YEARMONTH,
        };
        let mut buf = [0u16; 128];
        // SAFETY: valid SYSTEMTIME and output buffer; null locale = the user's Regional Format.
        let n = unsafe { GetDateFormatEx(PCWSTR::null(), flags, Some(&st), PCWSTR::null(), Some(&mut buf), PCWSTR::null()) };
        text(&buf, n)
    }

    pub fn time(h: u32, m: u32) -> Option<String> {
        let st = SYSTEMTIME { wYear: 2000, wMonth: 1, wDay: 1, wHour: h as u16, wMinute: m as u16, ..Default::default() };
        let mut buf = [0u16; 64];
        // SAFETY: as above.
        let n = unsafe { GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&st), PCWSTR::null(), Some(&mut buf)) };
        text(&buf, n)
    }

    pub fn time_secs(h: u32, m: u32, s: u32) -> Option<String> {
        let st = SYSTEMTIME {
            wYear: 2000,
            wMonth: 1,
            wDay: 1,
            wHour: h as u16,
            wMinute: m as u16,
            wSecond: s as u16,
            ..Default::default()
        };
        let mut buf = [0u16; 64];
        // SAFETY: as above.
        let n = unsafe { GetTimeFormatEx(PCWSTR::null(), Default::default(), Some(&st), PCWSTR::null(), Some(&mut buf)) };
        text(&buf, n)
    }

    fn locale_info(lctype: u32) -> Option<String> {
        let mut buf = [0u16; 32];
        // SAFETY: valid buffer; null locale = the user's Regional Format.
        let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), lctype, Some(&mut buf)) };
        text(&buf, n)
    }

    pub fn thousand_sep() -> Option<String> {
        locale_info(LOCALE_STHOUSAND)
    }

    pub fn decimal_sep() -> Option<String> {
        locale_info(LOCALE_SDECIMAL)
    }

    pub fn weekday_names() -> Option<[String; 7]> {
        // LOCALE_SSHORTESTDAYNAME1 is Monday ... 7 is Sunday.
        let mut out: [String; 7] = Default::default();
        for i in 0..7u32 {
            let name = locale_info(LOCALE_SSHORTESTDAYNAME1 + i)?;
            out[((i + 1) % 7) as usize] = name;
        }
        let _ = LOCALE_SSHORTESTDAYNAME7;
        Some(out)
    }

    pub fn ui_language() -> Option<String> {
        // SAFETY: plain query.
        let lang = unsafe { GetUserDefaultUILanguage() };
        let mut buf = [0u16; 85];
        // SAFETY: valid buffer.
        let n = unsafe { LCIDToLocaleName(u32::from(lang), Some(&mut buf), 0) };
        text(&buf, n)
    }
}

/// Tests and non-Windows builds: fixed en-US output so results do not depend on the PC.
#[cfg(any(not(windows), test))]
mod win {
    use chrono::NaiveDate;

    pub enum DateStyle {
        Short,
        Long,
        YearMonth,
    }

    pub fn date(_: NaiveDate, _: DateStyle) -> Option<String> {
        None
    }
    pub fn time(_: u32, _: u32) -> Option<String> {
        None
    }
    pub fn time_secs(_: u32, _: u32, _: u32) -> Option<String> {
        None
    }
    pub fn thousand_sep() -> Option<String> {
        None
    }
    pub fn decimal_sep() -> Option<String> {
        None
    }
    pub fn weekday_names() -> Option<[String; 7]> {
        None
    }
    pub fn ui_language() -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogs_parse_and_keep_placeholders() {
        for (code, json) in CATALOGS {
            let c = parse_catalog(json).unwrap_or_else(|e| panic!("{code}: {e}"));
            for (k, v) in &c {
                let ph = |s: &str| {
                    let mut p: Vec<String> = Vec::new();
                    let mut rest = s;
                    while let Some(i) = rest.find('{') {
                        let after = &rest[i + 1..];
                        if let Some(j) = after.find('}')
                            && j > 0
                            && after[..j].chars().all(|c| c.is_ascii_digit())
                        {
                            p.push(after[..j].to_string());
                        }
                        rest = after;
                    }
                    p.sort();
                    p
                };
                let key = base_key(k);
                assert_eq!(ph(key), ph(v), "{code}: placeholders differ for {k:?}");
                assert_eq!(key.matches('\n').count(), v.matches('\n').count(), "{code}: line breaks differ for {k:?}");
            }
        }
    }

    #[test]
    fn every_catalog_has_the_same_keys() {
        let keys = |json: &str| {
            let mut k: Vec<&str> = parse_catalog(json).unwrap().keys().copied().filter(|k| base_key(k) == *k).collect();
            k.sort();
            k
        };
        let first = keys(CATALOGS[0].1);
        for (code, json) in &CATALOGS[1..] {
            assert_eq!(keys(json), first, "{code} keys differ from {}", CATALOGS[0].0);
        }
    }

    /// Completeness: every key `Scripts/i18n_catalog.py extract` found is translated in every
    /// language (run `extract`, then `delta`, translate, `merge` when this fails).
    #[test]
    fn every_catalog_covers_every_extracted_key() {
        let keys: Vec<String> = serde_json::from_str(include_str!("../locales/keys.json")).unwrap();
        assert!(keys.len() > 1000, "keys.json looks empty");
        for (code, json) in CATALOGS {
            let c = parse_catalog(json).unwrap();
            let missing: Vec<&String> = keys.iter().filter(|k| !c.contains_key(k.as_str())).collect();
            assert!(missing.is_empty(), "{code}: {} keys missing, first {:?}", missing.len(), &missing[..missing.len().min(5)]);
        }
    }

    #[test]
    fn fill_and_plural() {
        assert_eq!(fill("{1} of {0}", &[&3, &"x"]), "x of 3");
        assert_eq!(fill("a {b} {9} {0}", &[&1]), "a {b} {9} 1");
        assert_eq!(plural_category("ru", 21), Plural::One);
        assert_eq!(plural_category("ru", 22), Plural::Few);
        assert_eq!(plural_category("ru", 12), Plural::Other);
        assert_eq!(plural_category("ru", 5), Plural::Other);
        assert_eq!(plural_category("de", 2), Plural::Other);
    }

    #[test]
    fn windows_tags_map_to_supported_languages() {
        assert_eq!(supported_code("ja-JP"), "ja");
        assert_eq!(supported_code("zh-Hans-CN"), "zh-CN");
        assert_eq!(supported_code("zh-CN"), "zh-CN");
        assert_eq!(supported_code("zh-TW"), "en");
        assert_eq!(supported_code("pt-PT"), "pt-BR");
        assert_eq!(supported_code("en-GB"), "en");
        assert_eq!(supported_code("nl-NL"), "en");
        assert_eq!(supported_code(""), "en");
        assert_eq!(resolve("vi"), "vi");
    }

    #[test]
    fn regional_fallbacks_in_tests_are_en_us() {
        assert_eq!(group_int(-1234567), "-1,234,567");
        assert_eq!(short_time(0, 5), "12:05 AM");
        assert_eq!(short_date(NaiveDate::from_ymd_opt(2026, 11, 25).unwrap()), "11/25/2026");
        assert_eq!(decimal(1.25, 1), "1.2");
    }
}
