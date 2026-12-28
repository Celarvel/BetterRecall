// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Languages of the app window and Setup, and the mapping from a Windows language tag to one of them.

use windows::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};

pub const SETUP_LANGUAGE_VALUE: &str = "SetupLanguage";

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

pub fn system_code() -> &'static str {
    let mut buf = [0u16; 85];
    // SAFETY: GetUserDefaultUILanguage has no preconditions and buf is a live buffer of the documented maximum locale name length.
    let n = unsafe { LCIDToLocaleName(u32::from(GetUserDefaultUILanguage()), Some(&mut buf), 0) };
    let len = usize::try_from(n).unwrap_or(0).saturating_sub(1);
    supported_code(&String::from_utf16_lossy(&buf[..len]))
}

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
        "zh" if t == "zh" || t.contains("hans") || t.ends_with("-cn") || t.ends_with("-sg") => "zh-CN",
        _ => "en",
    }
}
