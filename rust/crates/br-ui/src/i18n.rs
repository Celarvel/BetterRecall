// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! UI language (0.4.5): English source strings are the catalog keys.

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{DateTime, Datelike, Local, NaiveDate, Timelike, Utc};
use gpui::{App, Font, FontFallbacks, FontFeatures, FontStyle, FontWeight, SharedString};

use crate::fluent::typography::FONT_TEXT;

pub use br_contracts::languages::{LANGUAGES, supported_code};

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

const ENGLISH_WORDING: &str = include_str!("../locales/en.json");

type Catalog = HashMap<&'static str, &'static str>;

// LOCK: Relaxed atomic reads/swaps suffice because catalog initialization synchronizes via OnceLock.
static CURRENT: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static ENGLISH: Cell<bool> = const { Cell::new(false) };
}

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
        static WORDING: OnceLock<Catalog> = OnceLock::new();
        return Some(WORDING.get_or_init(|| parse_catalog(ENGLISH_WORDING).unwrap_or_default()));
    }
    let slots = LOADED.get_or_init(|| CATALOGS.iter().map(|_| OnceLock::new()).collect());
    let (_, json) = CATALOGS.get(index - 1)?;
    Some(slots[index - 1].get_or_init(|| parse_catalog(json).unwrap_or_default()))
}

pub fn current() -> &'static str {
    LANGUAGES[CURRENT.load(Ordering::Relaxed).min(LANGUAGES.len() - 1)].0
}

pub fn set_current(code: &str) -> bool {
    let idx = LANGUAGES.iter().position(|(c, _)| *c == code).unwrap_or(0);
    CURRENT.swap(idx, Ordering::Relaxed) != idx
}

pub fn resolve(setting: &str) -> &'static str {
    match LANGUAGES.iter().find(|(c, _)| *c == setting) {
        Some((c, _)) => c,
        None => supported_code(&system_ui_language()),
    }
}

pub fn apply_language_setting(setting: &str, cx: &mut App) {
    if set_current(resolve(setting)) {
        cx.refresh_windows();
    }
}

pub fn tr(en: &str) -> &str {
    match catalog(active()) {
        Some(c) => c.get(en).copied().unwrap_or(en),
        None => en,
    }
}

pub fn trf(en: &str, args: &[&dyn Display]) -> String {
    fill(tr(en), args)
}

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

pub fn font_fallbacks() -> FontFallbacks {
    let cjk: &[&str] = match current() {
        "ja" => &["Yu Gothic UI", "Meiryo UI", "Microsoft YaHei UI", "Malgun Gothic"],
        "ko" => &["Malgun Gothic", "Yu Gothic UI", "Microsoft YaHei UI"],
        "zh-CN" => &["Microsoft YaHei UI", "Yu Gothic UI", "Malgun Gothic"],
        _ => &["Segoe UI", "Yu Gothic UI", "Microsoft YaHei UI", "Malgun Gothic"],
    };
    let rest = ["Nirmala UI", "Leelawadee UI", "Segoe UI Historic", "Segoe UI Emoji", "Segoe UI Symbol"];
    FontFallbacks::from_fonts(cjk.iter().chain(rest.iter()).map(|s| s.to_string()).collect())
}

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

pub fn short_date(d: NaiveDate) -> String {
    win::date(d, win::DateStyle::Short).unwrap_or_else(|| format!("{}/{}/{}", d.month(), d.day(), d.year()))
}

pub fn long_date(d: NaiveDate) -> String {
    win::date(d, win::DateStyle::Long).unwrap_or_else(|| d.format("%A, %B %-d, %Y").to_string())
}

pub fn day_month_year(d: NaiveDate) -> String {
    win::date(d, win::DateStyle::NoWeekday).unwrap_or_else(|| d.format("%B %-d, %Y").to_string())
}

pub fn month_year(d: NaiveDate) -> String {
    win::date(d, win::DateStyle::YearMonth).unwrap_or_else(|| d.format("%B %Y").to_string())
}

pub fn long_time(h: u32, m: u32, s: u32) -> String {
    win::time_secs(h, m, s).unwrap_or_else(|| {
        let h12 = match h % 12 {
            0 => 12,
            v => v,
        };
        format!("{h12}:{m:02}:{s:02} {}", if h >= 12 { "PM" } else { "AM" })
    })
}

pub fn short_time(h: u32, m: u32) -> String {
    win::time(h, m).unwrap_or_else(|| {
        let h12 = match h % 12 {
            0 => 12,
            v => v,
        };
        format!("{h12}:{m:02} {}", if h >= 12 { "PM" } else { "AM" })
    })
}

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

pub fn local_full_date_time(ts: DateTime<Utc>) -> String {
    let l = ts.with_timezone(&Local);
    format!("{} {}", long_date(l.date_naive()), short_time(l.hour(), l.minute()))
}

pub fn local_short_date_time(ts: DateTime<Utc>) -> String {
    let l = ts.with_timezone(&Local);
    format!("{} {}", short_date(l.date_naive()), short_time(l.hour(), l.minute()))
}

pub fn weekday_short_names() -> [String; 7] {
    win::weekday_names().unwrap_or_else(|| ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"].map(String::from))
}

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

pub fn decimal(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    match win::decimal_sep() {
        Some(d) if d != "." => s.replacen('.', &d, 1),
        _ => s,
    }
}

pub fn system_ui_language() -> String {
    win::ui_language().unwrap_or_default()
}

#[cfg(all(windows, not(test)))]
mod win {
    use chrono::{Datelike, NaiveDate};
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::Globalization::{
        DATE_LONGDATE, DATE_SHORTDATE, DATE_YEARMONTH, ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx, GetLocaleInfoEx,
        GetTimeFormatEx, GetUserDefaultUILanguage, LCIDToLocaleName, LOCALE_SDECIMAL, LOCALE_SLONGDATE, LOCALE_SSHORTESTDAYNAME1,
        LOCALE_SSHORTESTDAYNAME7, LOCALE_STHOUSAND, TIME_NOSECONDS,
    };
    use windows::core::{HSTRING, PCWSTR};

    pub enum DateStyle {
        Short,
        Long,
        YearMonth,
        NoWeekday,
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
            DateStyle::NoWeekday => ENUM_DATE_FORMATS_FLAGS(0),
        };
        let picture = match style {
            DateStyle::NoWeekday => {
                let long = locale_info(LOCALE_SLONGDATE)?.replace("dddd", "");
                HSTRING::from(long.trim_matches([' ', ',']))
            }
            _ => HSTRING::new(),
        };
        let picture_ptr = if picture.is_empty() { PCWSTR::null() } else { PCWSTR(picture.as_ptr()) };
        let mut buf = [0u16; 128];
        // SAFETY: st is an initialized SYSTEMTIME, buf is a valid mutable UTF-16 slice, picture is null or
        //  a zero-terminated string that lives past the call, and a null locale selects the user default.
        let n = unsafe { GetDateFormatEx(PCWSTR::null(), flags, Some(&st), picture_ptr, Some(&mut buf), PCWSTR::null()) };
        text(&buf, n)
    }

    pub fn time(h: u32, m: u32) -> Option<String> {
        let st = SYSTEMTIME { wYear: 2000, wMonth: 1, wDay: 1, wHour: h as u16, wMinute: m as u16, ..Default::default() };
        let mut buf = [0u16; 64];
        // SAFETY: st is an initialized SYSTEMTIME, buf is a valid mutable UTF-16 slice, and null
        //  PCWSTR selects the user default locale and time picture.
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
        // SAFETY: st is an initialized SYSTEMTIME, buf is a valid mutable UTF-16 slice, and null
        //  PCWSTR selects the user default locale and time picture.
        let n = unsafe { GetTimeFormatEx(PCWSTR::null(), Default::default(), Some(&st), PCWSTR::null(), Some(&mut buf)) };
        text(&buf, n)
    }

    fn locale_info(lctype: u32) -> Option<String> {
        let mut buf = [0u16; 96];
        // SAFETY: buf is a valid mutable UTF-16 slice and null PCWSTR selects the user default locale.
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
        let mut out: [String; 7] = Default::default();
        for i in 0..7u32 {
            let name = locale_info(LOCALE_SSHORTESTDAYNAME1 + i)?;
            out[((i + 1) % 7) as usize] = name;
        }
        let _ = LOCALE_SSHORTESTDAYNAME7;
        Some(out)
    }

    pub fn ui_language() -> Option<String> {
        // SAFETY: GetUserDefaultUILanguage takes no pointers and returns the user's UI LANGID.
        let lang = unsafe { GetUserDefaultUILanguage() };
        let mut buf = [0u16; 85];
        // SAFETY: buf is a valid 85-u16 slice (LOCALE_NAME_MAX_LENGTH) passed with its exact length.
        let n = unsafe { LCIDToLocaleName(u32::from(lang), Some(&mut buf), 0) };
        text(&buf, n)
    }
}

#[cfg(any(not(windows), test))]
mod win {
    use chrono::NaiveDate;

    pub enum DateStyle {
        Short,
        Long,
        YearMonth,
        NoWeekday,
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
        let _why = br_testwhy::why!("documented: all 9 locale JSON catalogs must parse and preserve exact {n} placeholders and line-break counts (agents.md 3.11, 3.12)");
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
        let _why = br_testwhy::why!("documented: all 9 built-in locale JSON catalogs must define the exact same base key set (agents.md 3.11, 3.12)");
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

    #[test]
    fn every_catalog_covers_every_extracted_key() {
        let _why = br_testwhy::why!("f02d087: untranslated strings shipped when catalog keys lagged locales/keys.json; every locale must cover every extracted key (agents.md 3.11, 3.12)");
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
        let _why = br_testwhy::why!("documented: i18n trf/trn must support positional {0}/{1} substitution and Russian 3-form plural rules (agents.md 3.12)");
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
        let _why = br_testwhy::why!("documented: ui.language=auto maps Windows display language tags to the 10 supported locales with en fallback (agents.md 3.10, 3.12)");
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
    fn emoji_font_comes_before_the_one_colour_symbol_font() {
        let _why = br_testwhy::why!("0.8.0 donation note: emoji were drawn in the text colour because Segoe UI Symbol came before Segoe UI Emoji; the emoji font comes first now");
        let fonts = font_fallbacks();
        let at = |name: &str| fonts.fallback_list().iter().position(|f| f == name).unwrap();
        assert!(at("Segoe UI Emoji") < at("Segoe UI Symbol"));
    }

    #[test]
    fn regional_fallbacks_in_tests_are_en_us() {
        let _why = br_testwhy::why!("documented: date, time, and number formatters fall back to en-US formatting when Windows Regional Format APIs are unavailable (agents.md 3.12)");
        assert_eq!(group_int(-1234567), "-1,234,567");
        assert_eq!(short_time(0, 5), "12:05 AM");
        assert_eq!(short_date(NaiveDate::from_ymd_opt(2026, 11, 25).unwrap()), "11/25/2026");
        assert_eq!(decimal(1.25, 1), "1.2");
    }
}
