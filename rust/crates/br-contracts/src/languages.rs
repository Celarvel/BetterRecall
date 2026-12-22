// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Languages of the app window and Setup, and the mapping from a Windows language tag to one of them.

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
