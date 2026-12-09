// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Complete 1:1 port of WinUI `SettingsSchema.cs`, `SettingsEditor.cs`, `SettingsDiff.cs`,
//! `HotkeyFormat.cs`, `ShortcutRules.cs`, and `ModelsFormat` (`ModelsLogic.cs`) with verbatim
//! labels, descriptions, choices, warnings, gating rules, and validation from `Resources.resw`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use gpui::Keystroke;

use crate::fluent::icons::{
    CLOUD, COLOR_PALETTE, DIAGNOSTIC, DOCUMENT, DOWNLOAD, FEEDBACK, FILTER, FONT_SIZE, HELP, HIDE,
    INFO, KEYBOARD, LIGHTNING, LINK, LOCK, MONITOR, PHOTO, ROBOT, SEARCH, SHIELD, SPEED_HIGH,
    STOPWATCH, STORAGE, VIDEO, VOLUME,
};
use crate::i18n::{tr, trf};
use crate::views::engine_choice;

use crate::mock::{GpuInfo, ModelsList, Settings};

#[derive(Debug, Clone, Copy)]
pub struct SettingsNavGroup {
    pub id: &'static str,
    pub label: &'static str,
    pub glyph: &'static str,
}

pub const SETTINGS_NAV_GROUPS: &[SettingsNavGroup] = &[
    SettingsNavGroup { id: "appearance", label: "Appearance", glyph: COLOR_PALETTE },
    SettingsNavGroup { id: "shortcuts", label: "Keyboard shortcuts", glyph: KEYBOARD },
    SettingsNavGroup { id: "privacy", label: "Privacy", glyph: SHIELD },
    SettingsNavGroup { id: "redaction", label: "Redaction", glyph: HIDE },
    SettingsNavGroup { id: "nsfw", label: "Explicit images", glyph: FILTER },
    SettingsNavGroup { id: "security", label: "Security", glyph: LOCK },
    SettingsNavGroup { id: "osIntegrity", label: "OS Integrity", glyph: SHIELD },
    SettingsNavGroup { id: "ipc", label: "IPC and MCP", glyph: LINK },
    SettingsNavGroup { id: "mcpTools", label: "MCP tools and approvals", glyph: ROBOT },
    SettingsNavGroup { id: "audit", label: "Audit log", glyph: DIAGNOSTIC },
    SettingsNavGroup { id: "capture", label: "Screen capture", glyph: MONITOR },
    SettingsNavGroup { id: "keyframes", label: "Keyframes", glyph: PHOTO },
    SettingsNavGroup { id: "replay", label: "Instant replay", glyph: VIDEO },
    SettingsNavGroup { id: "audio", label: "Audio", glyph: VOLUME },
    SettingsNavGroup { id: "storage", label: "Storage and retention", glyph: STORAGE },
    SettingsNavGroup { id: "ocr", label: "Text recognition", glyph: FONT_SIZE },
    SettingsNavGroup { id: "index", label: "Search and index", glyph: SEARCH },
    SettingsNavGroup { id: "performance", label: "Performance mode", glyph: SPEED_HIGH },
    SettingsNavGroup { id: "inference", label: "Processor and graphics", glyph: LIGHTNING },
    SettingsNavGroup { id: "governance", label: "Power and load", glyph: STOPWATCH },
    SettingsNavGroup { id: "models", label: "Models", glyph: DOWNLOAD },
    SettingsNavGroup { id: "ai", label: "Cloud describe", glyph: CLOUD },
    SettingsNavGroup { id: "bench", label: "Benchmark", glyph: SPEED_HIGH },
    SettingsNavGroup { id: "log", label: "Logs and diagnostics", glyph: DOCUMENT },
    SettingsNavGroup { id: "help", label: "Help", glyph: HELP },
    SettingsNavGroup { id: "about", label: "About", glyph: INFO },
];

#[derive(Debug, Clone, Copy)]
pub struct SettingsCategory {
    pub id: &'static str,
    pub label: &'static str,
    pub glyph: &'static str,
    pub subs: &'static [&'static str],
}

pub const SETTINGS_CATEGORIES: &[SettingsCategory] = &[
    SettingsCategory {
        id: "appearanceBehavior",
        label: "Appearance & Behavior",
        glyph: COLOR_PALETTE,
        subs: &["appearance", "shortcuts"],
    },
    SettingsCategory {
        id: "privacySecurity",
        label: "Privacy & Security",
        glyph: SHIELD,
        subs: &["privacy", "redaction", "nsfw", "security", "osIntegrity", "ipc", "mcpTools", "audit"],
    },
    SettingsCategory {
        id: "captureSearch",
        label: "Capture & Search",
        glyph: MONITOR,
        subs: &["capture", "keyframes", "replay", "audio", "storage", "ocr", "index"],
    },
    SettingsCategory {
        id: "inferencePerformance",
        label: "Inference & Performance",
        glyph: SPEED_HIGH,
        subs: &["performance", "inference", "governance", "models", "ai"],
    },
    SettingsCategory {
        id: "diagnosticFeedback",
        label: "Diagnostic & Feedback",
        glyph: FEEDBACK,
        subs: &["bench", "log", "help", "about"],
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubTarget {
    Schema,
    View,
    ShellPage(crate::args::Page),
    MainPage(crate::args::Page),
}

#[derive(Debug, Clone, Copy)]
pub struct SubCategory {
    pub id: &'static str,
    pub description: &'static str,
    pub target: SubTarget,
    pub related: &'static [(&'static str, &'static str)],
}

const fn sub(id: &'static str, description: &'static str, target: SubTarget) -> SubCategory {
    SubCategory { id, description, target, related: &[] }
}

pub const SUB_CATEGORIES: &[SubCategory] = &[
    sub("appearance", "Language, theme, accent color, startup", SubTarget::Schema),
    sub(
        "shortcuts",
        "Search, pause, replay and panic shortcuts",
        SubTarget::ShellPage(crate::args::Page::Shortcuts),
    ),
    sub("privacy", "Excluded apps and windows, search history", SubTarget::Schema),
    sub("redaction", "Passwords, card numbers and other text blacked out", SubTarget::Schema),
    SubCategory {
        related: &[("models", "Models")],
        ..sub("nsfw", "Filter strength and model precision", SubTarget::Schema)
    },
    sub("security", "Unlock, relock times, key protection", SubTarget::Schema),
    sub("osIntegrity", "Check Windows startup locations for changes", SubTarget::View),
    SubCategory {
        related: &[("mcpTools", "MCP tools and approvals")],
        ..sub("ipc", "Local scripts and AI assistants", SubTarget::Schema)
    },
    sub(
        "mcpTools",
        "Tools and approvals for AI assistants",
        SubTarget::MainPage(crate::args::Page::Mcp),
    ),
    sub(
        "audit",
        "What left this PC and what assistants did",
        SubTarget::ShellPage(crate::args::Page::Audit),
    ),
    sub("capture", "Interval, monitors, change detection", SubTarget::Schema),
    sub("keyframes", "Image format, quality, thumbnail cache", SubTarget::Schema),
    sub("replay", "Length, frame rate, encoder, exports", SubTarget::Schema),
    SubCategory {
        related: &[("models", "Models")],
        ..sub("audio", "System audio, microphone, speech model", SubTarget::Schema)
    },
    sub("storage", "Disk space limits and how long history is kept", SubTarget::Schema),
    SubCategory {
        related: &[("models", "Models")],
        ..sub("ocr", "Engine, languages, device", SubTarget::Schema)
    },
    SubCategory {
        related: &[("models", "Models"), ("bench", "Benchmark")],
        ..sub("index", "Search model, runtime, index size, reindex", SubTarget::Schema)
    },
    SubCategory {
        related: &[("bench", "Benchmark"), ("governance", "Power and load")],
        ..sub("performance", "Speed, power, and resource budget", SubTarget::View)
    },
    SubCategory {
        related: &[("bench", "Benchmark"), ("governance", "Power and load")],
        ..sub("inference", "AI device, graphics adapter, processor threads", SubTarget::Schema)
    },
    sub("governance", "Battery, background priority, giving the GPU to other programs", SubTarget::Schema),
    sub("models", "Download and remove models, Full or Lite", SubTarget::View),
    sub("ai", "Describe captures with a cloud model", SubTarget::Schema),
    sub(
        "bench",
        "Measure this PC and get recommended settings",
        SubTarget::ShellPage(crate::args::Page::Bench),
    ),
    sub("log", "Log detail and the diagnostics report", SubTarget::Schema),
    sub("help", "User guide, report a problem", SubTarget::ShellPage(crate::args::Page::Help)),
    sub(
        "about",
        "Version, updates, Developer Mode",
        SubTarget::ShellPage(crate::args::Page::About),
    ),
];

pub fn sub_category(id: &str) -> Option<&'static SubCategory> {
    SUB_CATEGORIES.iter().find(|s| s.id == id)
}

pub fn category(id: &str) -> Option<&'static SettingsCategory> {
    SETTINGS_CATEGORIES.iter().find(|c| c.id == id)
}

pub fn category_of_sub(sub: &str) -> Option<&'static SettingsCategory> {
    SETTINGS_CATEGORIES.iter().find(|c| c.subs.contains(&sub))
}

pub fn subs_for(cat: &str) -> Vec<&'static SubCategory> {
    category(cat)
        .map(|c| c.subs.iter().filter_map(|s| sub_category(s)).collect())
        .unwrap_or_default()
}

pub fn category_label(id: &str) -> &'static str {
    tr(category(id).map(|c| c.label).unwrap_or("Settings"))
}

pub fn perf_mode_label(mode: br_contracts::performance::PerfMode) -> &'static str {
    use br_contracts::performance::PerfMode;
    match mode {
        PerfMode::Throttled => tr("Throttled"),
        PerfMode::Low => tr("Low"),
        PerfMode::Normal => tr("Normal"),
        PerfMode::High => tr("High"),
        PerfMode::Highest => tr("Highest"),
        PerfMode::FullSteam => tr("Full Steam Ahead"),
    }
}

pub const PAGE_KEYS: &[(&str, &str)] = &[
    ("performance.", "performance"),
    ("hotkeys.", "shortcuts"),
    ("update.auto", "about"),
    ("developer.mode", "about"),
    ("inference.fake", "about"),
    ("inference.edition", "models"),
    ("inference.embeddingPrecision", "models"),
    ("inference.nerPrecision", "models"),
    ("ocr.model", "models"),
    ("ocr.precision", "models"),
    ("security.osIntegrity", "osIntegrity"),
    ("mcp.tools", "mcpTools"),
    ("mcp.fullImages", "mcpTools"),
    ("mcp.bypassPermissions", "mcpTools"),
];

#[cfg(test)]
pub const HIDDEN_KEYS: &[&str] = &[
    "ui.onboarded",
    "ui.donateShown",
    "ui.donateHidden",
    "ui.noticesHidden",
    "ui.settingsCollapsed",
    "inference.residencyEnabled",
];

pub fn sub_of_key(key: &str) -> Option<&'static str> {
    if let Some(d) = ALL_SETTINGS.iter().find(|d| d.key.eq_ignore_ascii_case(key)) {
        return Some(d.group);
    }
    let lower = key.to_ascii_lowercase();
    PAGE_KEYS.iter().find_map(|(k, sub)| {
        let k_lower = k.to_ascii_lowercase();
        let hit = if k.ends_with('.') {
            lower.starts_with(&k_lower)
        } else {
            lower == k_lower
        };
        hit.then_some(*sub)
    })
}

fn canonical_key(key: &str) -> Option<&'static str> {
    if let Some(d) = ALL_SETTINGS.iter().find(|d| d.key.eq_ignore_ascii_case(key)) {
        return Some(d.key);
    }
    if let Some((k, _)) = PAGE_KEYS
        .iter()
        .find(|(k, _)| !k.ends_with('.') && k.eq_ignore_ascii_case(key))
    {
        return Some(k);
    }
    if let Some(s) = SHORTCUT_SPECS.iter().find(|s| s.key.eq_ignore_ascii_case(key)) {
        return Some(s.key);
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsRoute {
    Category(&'static str),
    Sub(&'static str),
    Setting { sub: &'static str, key: &'static str },
}

impl SettingsRoute {
    pub fn sub(&self) -> Option<&'static str> {
        match *self {
            Self::Category(_) => None,
            Self::Sub(s) | Self::Setting { sub: s, .. } => Some(s),
        }
    }

    pub fn category(&self) -> &'static SettingsCategory {
        let found = match *self {
            Self::Category(c) => category(c),
            Self::Sub(s) | Self::Setting { sub: s, .. } => category_of_sub(s),
        };
        found.unwrap_or(&SETTINGS_CATEGORIES[0])
    }

    pub fn page(&self) -> Self {
        match *self {
            Self::Setting { sub, .. } => Self::Sub(sub),
            r => r,
        }
    }

    pub fn crumbs(&self) -> Vec<(SettingsRoute, &'static str)> {
        let cat = self.category();
        let mut out = vec![(Self::Category(cat.id), tr(cat.label))];
        if let Some(s) = self.sub() {
            out.push((Self::Sub(s), group_label(s)));
        }
        out
    }
}

pub fn resolve_route(param: Option<&str>) -> SettingsRoute {
    let first = SettingsRoute::Category(SETTINGS_CATEGORIES[0].id);
    let Some(p) = param.map(str::trim).filter(|p| !p.is_empty()) else {
        return first;
    };
    if p.contains('.') {
        return match (sub_of_key(p), canonical_key(p)) {
            (Some(sub), Some(key)) => SettingsRoute::Setting { sub, key },
            (Some(sub), None) => SettingsRoute::Sub(sub),
            _ => first,
        };
    }
    if let Some(c) = SETTINGS_CATEGORIES.iter().find(|c| c.id.eq_ignore_ascii_case(p)) {
        return SettingsRoute::Category(c.id);
    }
    let p = renamed_group(p).unwrap_or(p);
    match SETTINGS_NAV_GROUPS.iter().find(|g| g.id.eq_ignore_ascii_case(p)) {
        Some(g) => SettingsRoute::Sub(g.id),
        None => first,
    }
}

pub fn page_of_route(route: SettingsRoute) -> Option<crate::args::Page> {
    match route.sub().and_then(sub_category)?.target {
        SubTarget::ShellPage(p) | SubTarget::MainPage(p) => Some(p),
        SubTarget::Schema | SubTarget::View => None,
    }
}

pub fn parse_page_route(route: &str) -> Option<(crate::args::Page, Option<String>)> {
    use crate::args::Page;
    let norm = |s: &str| {
        s.chars()
            .filter(|c| *c != '-' && *c != '_')
            .collect::<String>()
            .to_ascii_lowercase()
    };
    let mut parts = route.trim().trim_matches('/').split('/');
    let head = parts.next()?.to_ascii_lowercase();
    if head != "settings" {
        if parts.next().is_some() {
            return None;
        }
        return Page::from_nav_id(&head).map(|p| (p, None));
    }
    let Some(cat) = parts.next() else {
        return Some((Page::Settings, None));
    };
    let c = SETTINGS_CATEGORIES.iter().find(|c| norm(c.id) == norm(cat))?;
    let Some(sub) = parts.next() else {
        return Some((Page::Settings, Some(c.id.to_string())));
    };
    let s = c.subs.iter().copied().find(|s| norm(s) == norm(sub))?;
    let route = match parts.next() {
        None => SettingsRoute::Sub(s),
        Some(key) => match resolve_route(Some(key)) {
            r @ SettingsRoute::Setting { sub, .. } if sub == s => r,
            _ => return None,
        },
    };
    if parts.next().is_some() {
        return None;
    }
    if let Some(p) = page_of_route(route) {
        return Some((p, None));
    }
    let param = match route {
        SettingsRoute::Category(c) => c,
        SettingsRoute::Sub(s) => s,
        SettingsRoute::Setting { key, .. } => key,
    };
    Some((Page::Settings, Some(param.to_string())))
}

pub fn keys_to_sync(
    all: &[&'static str],
    pending: &[&'static str],
    focused: Option<&'static str>,
) -> Vec<&'static str> {
    all.iter()
        .copied()
        .filter(|k| !pending.contains(k) && focused != Some(*k))
        .collect()
}

#[cfg(test)]
pub fn settings_path(route: SettingsRoute) -> String {
    std::iter::once(tr("Settings"))
        .chain(route.crumbs().into_iter().map(|(_, l)| l))
        .collect::<Vec<_>>()
        .join(" > ")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub route: SettingsRoute,
    pub label: String,
    pub path: String,
    pub score: u8,
}

pub const PAGE_SEARCH: &[(&str, &str)] = &[
    ("models", "OCR model, search model, speech model, Whisper, precision, Lite, Full, download"),
    ("about", "update, version, changelog, Developer Mode"),
    ("osIntegrity", "backdoor, startup, autorun, services, scheduled tasks"),
    ("bench", "benchmark, speed, recommended settings, NPU, GPU"),
    ("audit", "audit log, history of sends, assistants, MCP calls"),
    ("help", "user guide, report a problem, bug, feedback"),
    ("mcpTools", "MCP tools, approvals, full images, bypass permissions"),
];

pub const SEARCH_MAX: usize = 8;

fn search_score(query: &str, labels: &[&str], extra: &[&str]) -> u8 {
    let mut best = 0;
    for l in labels {
        let l = l.to_lowercase();
        if l.starts_with(query) {
            return 3;
        }
        if l
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| !w.is_empty() && w.starts_with(query))
        {
            best = best.max(2);
        }
    }
    if best == 0 && extra.iter().any(|e| e.to_lowercase().contains(query)) {
        best = 1;
    }
    best
}

pub fn search_settings(query: &str, max: usize) -> Vec<SearchHit> {
    search_settings_in(query, max, &|en| tr(en))
}

fn search_settings_in(
    query: &str,
    max: usize,
    tr: &dyn Fn(&'static str) -> &'static str,
) -> Vec<SearchHit> {
    let crumb_path = |route: SettingsRoute| {
        let cat = route.category();
        let mut parts = vec![tr(cat.label)];
        if let Some(sub) = route.sub()
            && let Some(g) = SETTINGS_NAV_GROUPS.iter().find(|g| g.id == sub)
        {
            parts.push(tr(g.label));
        }
        parts.join(" > ")
    };
    let q = query.trim().to_lowercase();
    if q.is_empty() || max == 0 {
        return Vec::new();
    }
    let mut hits: Vec<SearchHit> = Vec::new();
    for d in ALL_SETTINGS {
        let desc = d.description.unwrap_or("");
        let score = search_score(&q, &[tr(d.label), d.label], &[tr(desc), desc, d.key]);
        if score > 0 {
            let route = SettingsRoute::Setting { sub: d.group, key: d.key };
            hits.push(SearchHit {
                route,
                label: tr(d.label).to_string(),
                path: crumb_path(route),
                score,
            });
        }
    }
    for s in SUB_CATEGORIES {
        let g = SETTINGS_NAV_GROUPS.iter().find(|g| g.id == s.id);
        let label = g.map(|g| g.label).unwrap_or(s.id);
        let words = PAGE_SEARCH.iter().find(|(id, _)| *id == s.id).map(|(_, w)| *w).unwrap_or("");
        let score = search_score(&q, &[tr(label), label], &[tr(s.description), s.description, words]);
        if score > 0 {
            let route = SettingsRoute::Sub(s.id);
            hits.push(SearchHit {
                route,
                label: tr(label).to_string(),
                path: tr(route.category().label).to_string(),
                score,
            });
        }
    }
    for c in SETTINGS_CATEGORIES {
        let score = search_score(&q, &[tr(c.label), c.label], &[]);
        if score > 0 {
            hits.push(SearchHit {
                route: SettingsRoute::Category(c.id),
                label: tr(c.label).to_string(),
                path: tr("Settings").to_string(),
                score,
            });
        }
    }
    for s in SHORTCUT_SPECS {
        let score = search_score(&q, &[tr(s.label), s.label], &[]);
        if score > 0 {
            let route = SettingsRoute::Setting { sub: "shortcuts", key: s.key };
            hits.push(SearchHit {
                route,
                label: tr(s.label).to_string(),
                path: crumb_path(route),
                score,
            });
        }
    }
    hits.sort_by_key(|h| std::cmp::Reverse(h.score));
    hits.truncate(max);
    hits
}

pub fn renamed_group(id: &str) -> Option<&'static str> {
    if id.eq_ignore_ascii_case("retention") {
        Some("storage")
    } else if id.eq_ignore_ascii_case("update") {
        Some("about")
    } else {
        None
    }
}

pub const PAGE_GROUPS: [(&str, crate::args::Page); 5] = [
    ("shortcuts", crate::args::Page::Shortcuts),
    ("bench", crate::args::Page::Bench),
    ("audit", crate::args::Page::Audit),
    ("help", crate::args::Page::Help),
    ("about", crate::args::Page::About),
];

pub fn page_of_group(id: &str) -> Option<crate::args::Page> {
    PAGE_GROUPS.iter().find(|(g, _)| *g == id).map(|(_, p)| *p)
}

pub fn group_of_page(page: crate::args::Page) -> Option<&'static str> {
    PAGE_GROUPS
        .iter()
        .find(|(_, p)| *p == page)
        .map(|(g, _)| *g)
}

pub fn group_label(id: &str) -> &'static str {
    tr(SETTINGS_NAV_GROUPS
        .iter()
        .find(|g| g.id == id)
        .map(|g| g.label)
        .unwrap_or("Appearance"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKind {
    ReadOnlyBool,
    Bool,
    Int,
    Double,
    Choice,
    IntChoice,
    Text,
    Path,
    StringList,
    IntList,
    Adapter,
}

#[derive(Debug, Clone, Copy)]
pub struct SettingChoice {
    pub value: &'static str,
    pub label: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct SettingDescriptor {
    pub key: &'static str,
    pub group: &'static str,
    pub kind: SettingKind,
    pub label: &'static str,
    pub description: Option<&'static str>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub choices: &'static [SettingChoice],
    pub warning: Option<&'static str>,
    pub enabled_when: Option<(&'static str, &'static str)>,
}

impl SettingDescriptor {
    pub fn is_wide(&self) -> bool {
        matches!(self.kind, SettingKind::StringList | SettingKind::Path)
    }

    pub fn is_enabled(&self, s: &Settings) -> bool {
        if crate::views::edition::key_reason(self.key, s).is_some() {
            return false;
        }
        let Some((gate_key, gate_val)) = self.enabled_when else {
            return true;
        };
        let cur = get_setting_gate_value(s, gate_key);
        let open = match (gate_val.strip_prefix('!'), gate_val.strip_suffix('*')) {
            (Some(not), _) => cur != not,
            (None, Some(prefix)) => cur.starts_with(prefix),
            (None, None) => cur == gate_val,
        };
        if !open {
            return false;
        }
        find_descriptor(gate_key).is_none_or(|parent| parent.is_enabled(s))
    }

    pub fn number_step(&self) -> f64 {
        if self.kind == SettingKind::Double {
            return if self.max.is_some_and(|m| m <= 1.0) {
                0.01
            } else {
                0.5
            };
        }
        match self.max.unwrap_or(100.0) {
            m if m >= 100_000.0 => 1000.0,
            m if m >= 10_000.0 => 100.0,
            m if m >= 1_000.0 => 10.0,
            _ => 1.0,
        }
    }

    pub fn inline_error(&self) -> String {
        match self.kind {
            SettingKind::Int | SettingKind::Double | SettingKind::IntList => {
                if let (Some(lo), Some(hi)) = (self.min, self.max) {
                    let lo_s = format_num(lo);
                    let hi_s = if self.key == "ipc.defaultResults" {
                        tr("Maximum results").to_string()
                    } else {
                        format_num(hi)
                    };
                    return trf("Enter a value from {0} to {1}.", &[&lo_s, &hi_s]);
                }
                tr("This value is not allowed.").to_string()
            }
            SettingKind::Path => tr("Enter a full path, such as D:\\Folder.").to_string(),
            SettingKind::StringList if self.key == "ipc.allowClients" => {
                tr("Enter a full path, such as D:\\Folder.").to_string()
            }
            SettingKind::Text if self.key == "ipc.pipeName" => {
                tr("Use 1 to 64 letters, digits, dots, dashes or underscores. Names that start with BetterRecall.ui, BetterRecall.mcp or BetterRecall.worker are taken.").to_string()
            }
            _ => tr("This value is not allowed.").to_string(),
        }
    }
}

pub fn format_num(v: f64) -> String {
    if (v - v.trunc()).abs() < 1e-6 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

const CHOICES_THEME: &[SettingChoice] = &[
    SettingChoice { value: "system", label: "Use Windows setting" },
    SettingChoice { value: "light", label: "Light" },
    SettingChoice { value: "dark", label: "Dark" },
    SettingChoice { value: "catppuccin-latte", label: "Catppuccin Latte" },
    SettingChoice { value: "catppuccin-frappe", label: "Catppuccin Frappé" },
    SettingChoice { value: "catppuccin-macchiato", label: "Catppuccin Macchiato" },
    SettingChoice { value: "catppuccin-mocha", label: "Catppuccin Mocha" },
];
const CHOICES_LANGUAGE: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Same as Windows" },
    SettingChoice { value: "en", label: "English" },
    SettingChoice { value: "ja", label: "\u{65e5}\u{672c}\u{8a9e}" },
    SettingChoice { value: "ko", label: "\u{d55c}\u{ad6d}\u{c5b4}" },
    SettingChoice { value: "de", label: "Deutsch" },
    SettingChoice { value: "zh-CN", label: "\u{7b80}\u{4f53}\u{4e2d}\u{6587}" },
    SettingChoice { value: "es", label: "Espa\u{f1}ol" },
    SettingChoice { value: "fr", label: "Fran\u{e7}ais" },
    SettingChoice { value: "pt-BR", label: "Portugu\u{ea}s (Brasil)" },
    SettingChoice { value: "vi", label: "Ti\u{1ebf}ng Vi\u{1ec7}t" },
    SettingChoice { value: "ru", label: "\u{420}\u{443}\u{441}\u{441}\u{43a}\u{438}\u{439}" },
];

const CHOICES_CATPPUCCIN_ACCENT: &[SettingChoice] = &[
    SettingChoice { value: "rosewater", label: "Rosewater" },
    SettingChoice { value: "flamingo", label: "Flamingo" },
    SettingChoice { value: "pink", label: "Pink" },
    SettingChoice { value: "mauve", label: "Mauve" },
    SettingChoice { value: "red", label: "Red" },
    SettingChoice { value: "maroon", label: "Maroon" },
    SettingChoice { value: "peach", label: "Peach" },
    SettingChoice { value: "yellow", label: "Yellow" },
    SettingChoice { value: "green", label: "Green" },
    SettingChoice { value: "teal", label: "Teal" },
    SettingChoice { value: "sky", label: "Sky" },
    SettingChoice { value: "sapphire", label: "Sapphire" },
    SettingChoice { value: "blue", label: "Blue" },
    SettingChoice { value: "lavender", label: "Lavender" },
];
const CHOICES_KF_FORMAT: &[SettingChoice] = &[
    SettingChoice { value: "avif", label: "AVIF (smallest)" },
    SettingChoice { value: "webp", label: "WebP" },
    SettingChoice { value: "jxl", label: "JPEG XL" },
    SettingChoice { value: "jpeg", label: "JPEG" },
];
const CHOICES_REPLAY_FPS: &[SettingChoice] = &[
    SettingChoice { value: "10", label: "10 fps" },
    SettingChoice { value: "15", label: "15 fps" },
    SettingChoice { value: "24", label: "24 fps" },
    SettingChoice { value: "25", label: "25 fps" },
    SettingChoice { value: "30", label: "30 fps" },
    SettingChoice { value: "48", label: "48 fps" },
    SettingChoice { value: "50", label: "50 fps" },
    SettingChoice { value: "60", label: "60 fps" },
    SettingChoice { value: "72", label: "72 fps" },
    SettingChoice { value: "75", label: "75 fps" },
    SettingChoice { value: "90", label: "90 fps" },
    SettingChoice { value: "100", label: "100 fps" },
    SettingChoice { value: "120", label: "120 fps" },
    SettingChoice { value: "144", label: "144 fps" },
    SettingChoice { value: "165", label: "165 fps" },
    SettingChoice { value: "240", label: "240 fps" },
];
const CHOICES_REPLAY_LAYOUT: &[SettingChoice] = &[
    SettingChoice { value: "composited", label: "Composited (one video)" },
    SettingChoice { value: "perMonitor", label: "Per monitor" },
];
const CHOICES_REPLAY_RES: &[SettingChoice] = &[
    SettingChoice { value: "native", label: "Native" },
    SettingChoice { value: "2160p", label: "2160p" },
    SettingChoice { value: "1440p", label: "1440p" },
    SettingChoice { value: "1080p", label: "1080p" },
    SettingChoice { value: "900p", label: "900p" },
    SettingChoice { value: "720p", label: "720p" },
    SettingChoice { value: "540p", label: "540p" },
    SettingChoice { value: "scale", label: "Scale by percent" },
];
const CHOICES_REPLAY_ENC: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic" },
    SettingChoice { value: "av1", label: "AV1" },
    SettingChoice { value: "hevc", label: "HEVC" },
    SettingChoice { value: "h264", label: "H.264" },
];
const CHOICES_WHISPER: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic (benchmark)" },
    SettingChoice { value: "large-v3-turbo", label: "Large v3 Turbo (822 MB)" },
    SettingChoice { value: "small", label: "Small (about 250 MB)" },
    SettingChoice { value: "base", label: "Base (about 80 MB)" },
];
const CHOICES_NSFW_DEV: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Auto (NPU, then integrated GPU, then graphics card, then CPU)" },
    SettingChoice { value: "npu", label: "NPU" },
    SettingChoice { value: "igpu", label: "Integrated GPU" },
    SettingChoice { value: "gpu", label: "Graphics card" },
    SettingChoice { value: "cpu", label: "CPU" },
];
const CHOICES_OCR_ENGINE: &[SettingChoice] = &[
    SettingChoice { value: "onnx", label: "BetterRecall OCR" },
    SettingChoice { value: "windows", label: "Windows" },
];
const CHOICES_OCR_DEV: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Auto (NPU, then integrated GPU, then CPU)" },
    SettingChoice { value: "npu", label: "NPU" },
    SettingChoice { value: "igpu", label: "Integrated GPU" },
    SettingChoice { value: "gpu", label: "Graphics card" },
    SettingChoice { value: "cpu", label: "CPU" },
];
const CHOICES_INDEX_DIM: &[SettingChoice] = &[
    SettingChoice { value: "768", label: "768 (most accurate)" },
    SettingChoice { value: "512", label: "512" },
    SettingChoice { value: "256", label: "256 (smallest)" },
];
const CHOICES_INF_DEV: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic" },
    SettingChoice { value: "npu", label: "NPU" },
    SettingChoice { value: "gpu", label: "GPU" },
    SettingChoice { value: "cpu", label: "CPU" },
];
const CHOICES_GPU_YIELD: &[SettingChoice] = &[
    SettingChoice { value: "cpu", label: "Move to NPU or CPU" },
    SettingChoice { value: "pause", label: "Move to NPU or CPU, pause indexing" },
    SettingChoice { value: "off", label: "Keep using the GPU" },
];
const CHOICES_LAPTOP_MODE: &[SettingChoice] = &[
    SettingChoice { value: "npuElseCpu", label: "NPU, else CPU" },
    SettingChoice { value: "igpuOnAcOnly", label: "iGPU on AC only" },
    SettingChoice { value: "npuElseWindowsOcr", label: "NPU, Windows OCR" },
];
const CHOICES_FG_RELOCK: &[SettingChoice] = &[
    SettingChoice { value: "15", label: "15 minutes" },
    SettingChoice { value: "30", label: "30 minutes" },
    SettingChoice { value: "60", label: "1 hour" },
];
const CHOICES_BG_RELOCK: &[SettingChoice] = &[
    SettingChoice { value: "0", label: "Instant" },
    SettingChoice { value: "5", label: "5 minutes" },
    SettingChoice { value: "10", label: "10 minutes" },
    SettingChoice { value: "15", label: "15 minutes" },
    SettingChoice { value: "30", label: "30 minutes" },
    SettingChoice { value: "60", label: "1 hour" },
];
const CHOICES_INF_TOKENS: &[SettingChoice] = &[
    SettingChoice { value: "0", label: "Automatic" },
    SettingChoice { value: "70", label: "70 (fastest)" },
    SettingChoice { value: "140", label: "140" },
    SettingChoice { value: "280", label: "280 (most detail)" },
];
pub(crate) const CHOICES_CPU_THREADS: &[SettingChoice] = &[
    SettingChoice { value: "0", label: "Auto (recommended)" },
    SettingChoice { value: "1", label: "1" },
    SettingChoice { value: "2", label: "2" },
    SettingChoice { value: "3", label: "3" },
    SettingChoice { value: "4", label: "4" },
    SettingChoice { value: "5", label: "5" },
    SettingChoice { value: "6", label: "6" },
    SettingChoice { value: "7", label: "7" },
    SettingChoice { value: "8", label: "8" },
    SettingChoice { value: "9", label: "9" },
    SettingChoice { value: "10", label: "10" },
    SettingChoice { value: "11", label: "11" },
    SettingChoice { value: "12", label: "12" },
    SettingChoice { value: "13", label: "13" },
    SettingChoice { value: "14", label: "14" },
    SettingChoice { value: "15", label: "15" },
    SettingChoice { value: "16", label: "16" },
    SettingChoice { value: "17", label: "17" },
    SettingChoice { value: "18", label: "18" },
    SettingChoice { value: "19", label: "19" },
    SettingChoice { value: "20", label: "20" },
    SettingChoice { value: "21", label: "21" },
    SettingChoice { value: "22", label: "22" },
    SettingChoice { value: "23", label: "23" },
    SettingChoice { value: "24", label: "24" },
    SettingChoice { value: "25", label: "25" },
    SettingChoice { value: "26", label: "26" },
    SettingChoice { value: "27", label: "27" },
    SettingChoice { value: "28", label: "28" },
    SettingChoice { value: "29", label: "29" },
    SettingChoice { value: "30", label: "30" },
    SettingChoice { value: "31", label: "31" },
    SettingChoice { value: "32", label: "32" },
    SettingChoice { value: "33", label: "33" },
    SettingChoice { value: "34", label: "34" },
    SettingChoice { value: "35", label: "35" },
    SettingChoice { value: "36", label: "36" },
    SettingChoice { value: "37", label: "37" },
    SettingChoice { value: "38", label: "38" },
    SettingChoice { value: "39", label: "39" },
    SettingChoice { value: "40", label: "40" },
    SettingChoice { value: "41", label: "41" },
    SettingChoice { value: "42", label: "42" },
    SettingChoice { value: "43", label: "43" },
    SettingChoice { value: "44", label: "44" },
    SettingChoice { value: "45", label: "45" },
    SettingChoice { value: "46", label: "46" },
    SettingChoice { value: "47", label: "47" },
    SettingChoice { value: "48", label: "48" },
    SettingChoice { value: "49", label: "49" },
    SettingChoice { value: "50", label: "50" },
    SettingChoice { value: "51", label: "51" },
    SettingChoice { value: "52", label: "52" },
    SettingChoice { value: "53", label: "53" },
    SettingChoice { value: "54", label: "54" },
    SettingChoice { value: "55", label: "55" },
    SettingChoice { value: "56", label: "56" },
    SettingChoice { value: "57", label: "57" },
    SettingChoice { value: "58", label: "58" },
    SettingChoice { value: "59", label: "59" },
    SettingChoice { value: "60", label: "60" },
    SettingChoice { value: "61", label: "61" },
    SettingChoice { value: "62", label: "62" },
    SettingChoice { value: "63", label: "63" },
    SettingChoice { value: "64", label: "64" },
];
const CHOICES_KEY_PROT: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic" },
    SettingChoice { value: "tpm", label: "TPM" },
    SettingChoice { value: "passphrase", label: "Passphrase" },
    SettingChoice { value: "dpapi", label: "Windows (DPAPI)" },
];
const CHOICES_UNLOCK_METHOD: &[SettingChoice] = &[
    SettingChoice { value: "hello", label: "Windows Hello" },
    SettingChoice { value: "password", label: "Password" },
];
const CHOICES_LOG_LEVEL: &[SettingChoice] = &[
    SettingChoice { value: "debug", label: "Debug" },
    SettingChoice { value: "info", label: "Information" },
    SettingChoice { value: "warn", label: "Warnings" },
    SettingChoice { value: "error", label: "Errors" },
];
const CHOICES_AI_PROVIDER: &[SettingChoice] = &[
    SettingChoice { value: "gemini", label: "Google Gemini" },
    SettingChoice { value: "openai-compatible", label: "OpenAI-compatible" },
    SettingChoice { value: "claude", label: "Anthropic Claude" },
];
const CHOICES_AI_SHARE: &[SettingChoice] = &[
    SettingChoice { value: "textImages", label: "Text and redacted images" },
    SettingChoice { value: "text", label: "Text only (redacted)" },
    SettingChoice { value: "metadata", label: "Time, app and site only" },
];

pub const ALL_SETTINGS: &[SettingDescriptor] = &[
    SettingDescriptor {
        key: "ui.language", group: "appearance", kind: SettingKind::Choice,
        label: "Language",
        description: Some("Language of the BetterRecall windows. Dates, times and numbers follow the Windows Regional Format. The installer stays in English."),
        min: None, max: None, choices: CHOICES_LANGUAGE, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "ui.theme", group: "appearance", kind: SettingKind::Choice,
        label: "Theme",
        description: Some("Windows light or dark, or a Catppuccin flavor, for the BetterRecall windows. The tray icon follows the taskbar."),
        min: None, max: None, choices: CHOICES_THEME, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "ui.catppuccinAccent", group: "appearance", kind: SettingKind::Choice,
        label: "Catppuccin accent",
        description: Some("Accent color for the Catppuccin themes. The Windows themes use the system accent."),
        min: None, max: None, choices: CHOICES_CATPPUCCIN_ACCENT, warning: None,
        enabled_when: Some(("ui.theme", "catppuccin-*")),
    },
    SettingDescriptor {
        key: "ui.searchAlwaysOnTop", group: "appearance", kind: SettingKind::Bool,
        label: "Search window on top",
        description: Some("Keep the search window above other windows while it is open."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "ui.startMinimized", group: "appearance", kind: SettingKind::Bool,
        label: "Start minimized",
        description: Some("When BetterRecall starts, show only the tray icon. Off opens Home."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },

    SettingDescriptor {
        key: "capture.consented", group: "capture", kind: SettingKind::ReadOnlyBool,
        label: "Consent given",
        description: Some("Set when you agree on the first-run page."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "capture.enabled", group: "capture", kind: SettingKind::Bool,
        label: "Capture keyframes",
        description: Some("Turn off to stop taking screen images. Instant replay has its own switch."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "capture.intervalMs", group: "capture", kind: SettingKind::Int,
        label: "Keyframe interval (ms)",
        description: Some("Time between keyframes while the screen changes."),
        min: Some(500.0), max: Some(60000.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "capture.monitors", group: "capture", kind: SettingKind::IntList,
        label: "Monitors",
        description: Some("Monitor numbers to capture, separated by commas. Empty captures all."),
        min: Some(0.0), max: Some(63.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "capture.maxWidth", group: "capture", kind: SettingKind::Int,
        label: "Keyframe width (px)",
        description: Some("Keyframes are scaled down to this width."),
        min: Some(640.0), max: Some(3840.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "capture.dhashThreshold", group: "capture", kind: SettingKind::Int,
        label: "Change threshold",
        description: Some("A frame whose overall layout changed this much (0 to 32) is kept even below the minimum change. 0 turns this test off."),
        min: Some(0.0), max: Some(32.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "capture.dirtyMinPercent", group: "capture", kind: SettingKind::Double,
        label: "Minimum change (%)",
        description: Some("A timed capture is kept when this much of the screen changed since the last stored one; changed text counts five times. Window switches, typing pauses and scroll stops are always captured."),
        min: Some(0.0), max: Some(100.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "capture.eventTriggers", group: "capture", kind: SettingKind::Bool,
        label: "Capture on events",
        description: Some("Also take a keyframe on app switch, scroll stop and typing pause."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "capture.pauseOnFullscreen", group: "capture", kind: SettingKind::Bool,
        label: "Pause in full-screen apps",
        description: Some("Stops keyframes and inference while a game or presentation is full screen."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },

    SettingDescriptor {
        key: "keyframes.enabled", group: "keyframes", kind: SettingKind::Bool,
        label: "Keep keyframe images",
        description: Some("When off, images are deleted after indexing, and older results show only time, app and title."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "keyframes.format", group: "keyframes", kind: SettingKind::Choice,
        label: "Image format",
        description: Some("New keyframes only; stored images keep their format. AVIF is about 30% smaller than WebP for the same look."),
        min: None, max: None, choices: CHOICES_KF_FORMAT, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "keyframes.quality", group: "keyframes", kind: SettingKind::Int,
        label: "Image quality",
        description: None,
        min: Some(30.0), max: Some(95.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "keyframes.thumbCacheMb", group: "keyframes", kind: SettingKind::Int,
        label: "Preview cache (MB)",
        description: Some("Memory the agent uses for previews. Never written to disk."),
        min: Some(8.0), max: Some(1024.0), choices: &[], warning: None, enabled_when: None,
    },

    SettingDescriptor {
        key: "replay.enabled", group: "replay", kind: SettingKind::Bool,
        label: "Instant replay",
        description: Some("Keep the last minutes of screen and desktop audio in memory."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.seconds", group: "replay", kind: SettingKind::Int,
        label: "Length (seconds)",
        description: None,
        min: Some(15.0), max: Some(600.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.fps", group: "replay", kind: SettingKind::IntChoice,
        label: "Frame rate",
        description: None,
        min: None, max: None, choices: CHOICES_REPLAY_FPS, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.layout", group: "replay", kind: SettingKind::Choice,
        label: "Layout",
        description: Some("Composited records all monitors as one video with one encoder: least CPU and memory. Per monitor records one video per monitor at full quality, with one encoder each, so it uses more CPU and memory."),
        min: None, max: None, choices: CHOICES_REPLAY_LAYOUT, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.resolution", group: "replay", kind: SettingKind::Choice,
        label: "Resolution",
        description: Some("Height of each encoded video. The aspect ratio is kept and video is never scaled up."),
        min: None, max: None, choices: CHOICES_REPLAY_RES, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.scalePercent", group: "replay", kind: SettingKind::Int,
        label: "Scale (%)",
        description: Some("Used when Resolution is Scale by percent."),
        min: Some(25.0), max: Some(100.0), choices: &[], warning: None,
        enabled_when: Some(("replay.resolution", "scale")),
    },
    SettingDescriptor {
        key: "replay.encoder", group: "replay", kind: SettingKind::Choice,
        label: "Encoder",
        description: Some("Hardware video codec. Automatic tries AV1, then HEVC, then H.264."),
        min: None, max: None, choices: CHOICES_REPLAY_ENC, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.encoderAdapter", group: "replay", kind: SettingKind::Adapter,
        label: "Encoder graphics adapter",
        description: Some("Automatic uses the GPU your monitors are connected to. Or pick an adapter, or type part of its name."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.bitrateKbps", group: "replay", kind: SettingKind::Int,
        label: "Bitrate per encoded video (kbps)",
        description: Some("For the whole canvas in Composited layout, or for each monitor in Per monitor layout. Higher uses more memory."),
        min: Some(500.0), max: Some(50000.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.audio", group: "replay", kind: SettingKind::Bool,
        label: "Include desktop audio",
        description: None,
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.duringFullscreen", group: "replay", kind: SettingKind::Bool,
        label: "Keep recording in full-screen apps",
        description: None,
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.encryptExports", group: "replay", kind: SettingKind::Bool,
        label: "Encrypt saved replays",
        description: Some("Saved replays are encrypted on disk."),
        min: None, max: None, choices: &[],
        warning: Some("When off, saved replays are written as plain MP4 files that anyone with access to the folder can watch."),
        enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.exportDir", group: "replay", kind: SettingKind::Path,
        label: "Folder for unencrypted replays",
        description: Some("Used only when saved replays are not encrypted. Empty uses the BetterRecall data folder."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.notify", group: "replay", kind: SettingKind::Bool,
        label: "Notify after saving",
        description: Some("Shows a notification. Clicking it opens the replay list."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.searchable", group: "replay", kind: SettingKind::Bool,
        label: "Search saved replays",
        description: Some("When a replay is saved, a frame every few seconds is added to search as a Replay match that opens the replay at that moment."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "replay.sampleSeconds", group: "replay", kind: SettingKind::Int,
        label: "Seconds between replay frames",
        description: Some("Smaller finds more moments and uses more space."),
        min: Some(2.0), max: Some(60.0), choices: &[], warning: None,
        enabled_when: Some(("replay.searchable", "true")),
    },

    SettingDescriptor {
        key: "audio.system", group: "audio", kind: SettingKind::Bool,
        label: "Transcribe system audio",
        description: Some("Speech from apps, calls and videos becomes searchable text."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "audio.mic", group: "audio", kind: SettingKind::Bool,
        label: "Transcribe microphone",
        description: Some("Your own speech becomes searchable text."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "audio.language", group: "audio", kind: SettingKind::Text,
        label: "Language",
        description: Some("auto, or a language code such as en, vi or ja."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "audio.maxSegmentS", group: "audio", kind: SettingKind::Int,
        label: "Maximum segment (seconds)",
        description: None,
        min: Some(5.0), max: Some(30.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "audio.whisperModel", group: "audio", kind: SettingKind::Choice,
        label: "Speech model",
        description: Some("Automatic picks from the benchmark. A model that is not installed downloads after Save."),
        min: None, max: None, choices: CHOICES_WHISPER, warning: None, enabled_when: None,
    },

    SettingDescriptor {
        key: "privacy.denyProcesses", group: "privacy", kind: SettingKind::StringList,
        label: "Never capture these apps",
        description: Some("Process names, such as KeePass.exe. Screen and speech are not captured while one of these apps is in front. Sound such an app plays in the background can still be captured by system audio."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.denyPathPrefixes", group: "privacy", kind: SettingKind::StringList,
        label: "Never capture apps in these folders",
        description: Some("Full folder paths. Screen and speech are not captured while an app started from inside them is in front. Sound such an app plays in the background can still be captured by system audio."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.denyTitlePatterns", group: "privacy", kind: SettingKind::StringList,
        label: "Never capture windows whose title contains",
        description: Some("Text such as InPrivate. Screen and speech are not captured while such a window is in front; its background sound can still be captured by system audio."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.browserBadgeDetection", group: "privacy", kind: SettingKind::Bool,
        label: "Detect private browser windows",
        description: Some("Looks for the private-mode badge in Chrome, Edge and Brave. A failed check drops the frame."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.honorDisplayAffinity", group: "privacy", kind: SettingKind::Bool,
        label: "Respect apps that hide from capture",
        description: Some("Skip the keyframe while any visible window asks not to be captured."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.pauseOnLock", group: "privacy", kind: SettingKind::Bool,
        label: "Pause when the PC is locked",
        description: None,
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.nsfwFilter", group: "nsfw", kind: SettingKind::Bool,
        label: "Filter explicit images",
        description: Some("Explicit frames are deleted and never indexed."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.nsfwLevel", group: "nsfw", kind: SettingKind::Choice,
        label: engine_choice::NSFW_LEVEL_LABEL,
        description: Some(engine_choice::NSFW_LEVEL_DESC),
        min: None, max: None, choices: engine_choice::CHOICES_NSFW_LEVEL, warning: None,
        enabled_when: Some(("privacy.nsfwFilter", "true")),
    },
    SettingDescriptor {
        key: "privacy.nsfwThreshold", group: "nsfw", kind: SettingKind::Double,
        label: engine_choice::NSFW_THRESHOLD_LABEL,
        description: Some(engine_choice::NSFW_THRESHOLD_DESC),
        min: Some(0.5), max: Some(0.95), choices: &[], warning: None,
        enabled_when: Some(("privacy.nsfwLevel", "!balanced")),
    },
    SettingDescriptor {
        key: "privacy.nsfwPrecision", group: "nsfw", kind: SettingKind::Choice,
        label: engine_choice::NSFW_PRECISION_LABEL,
        description: Some("A build that is not installed downloads after Save."),
        min: None, max: None, choices: engine_choice::CHOICES_NSFW_PRECISION, warning: None,
        enabled_when: Some(("privacy.nsfwLevel", "!fast")),
    },
    SettingDescriptor {
        key: "privacy.nsfwDevice", group: "nsfw", kind: SettingKind::Choice,
        label: "Filter device",
        description: Some("Where the filter runs. If the chosen device fails, the CPU is used."),
        min: None, max: None, choices: CHOICES_NSFW_DEV, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.nsfwGpuAdapter", group: "nsfw", kind: SettingKind::Adapter,
        label: "Graphics card for the filter",
        description: Some("Automatic picks the first graphics card that is not integrated. Or pick one, or type part of its name."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("privacy.nsfwDevice", "gpu")),
    },
    SettingDescriptor {
        key: "privacy.panicPurgeMinutes", group: "privacy", kind: SettingKind::Int,
        label: "Panic purge (minutes)",
        description: Some("Panic flush also deletes this many recent minutes. 0 keeps stored data."),
        min: Some(0.0), max: Some(1440.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.recordSite", group: "privacy", kind: SettingKind::Bool,
        label: "Record the website",
        description: Some("Store the site of browser captures (host name only, like github.com), read from the address bar of Chromium browsers. Used by the website filter."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.searchHistory", group: "privacy", kind: SettingKind::Bool,
        label: "Search history",
        description: Some("Keep your searches in the encrypted store and show them as recent searches. Turning it off deletes them."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.searchHistoryMax", group: "privacy", kind: SettingKind::Int,
        label: "Searches to keep",
        description: Some("Older searches are forgotten."),
        min: Some(10.0), max: Some(1000.0), choices: &[], warning: None,
        enabled_when: Some(("privacy.searchHistory", "true")),
    },
    SettingDescriptor {
        key: "privacy.redactPasswords", group: "redaction", kind: SettingKind::Bool,
        label: "Hide passwords",
        description: Some("Black out password boxes in the active window and text after labels such as \"Password:\" in screenshots and replays."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.redactCards", group: "redaction", kind: SettingKind::Bool,
        label: "Hide card numbers",
        description: Some("Black out payment card numbers that pass the Luhn check."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.redactIds", group: "redaction", kind: SettingKind::Bool,
        label: "Hide IBANs and ID numbers",
        description: Some("Black out IBANs, US social security numbers and numbers after labels such as \"ID\", \"passport\" or \"tax number\"."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.redactBirthDates", group: "redaction", kind: SettingKind::Bool,
        label: "Hide birth dates",
        description: Some("Black out dates after labels such as \"Date of birth\"."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.redactEmails", group: "redaction", kind: SettingKind::Bool,
        label: "Hide email addresses",
        description: Some("Black out email addresses. Search no longer finds them."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.redactPhones", group: "redaction", kind: SettingKind::Bool,
        label: "Hide phone numbers",
        description: Some("Black out phone numbers."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "privacy.redactNames", group: "redaction", kind: SettingKind::Bool,
        label: "Hide people's names",
        description: Some("Black out names found by the name detector model. Needs text recognition. Can miss names and hide ordinary words."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ocr.enabled", "true")),
    },
    SettingDescriptor {
        key: "privacy.redactAddresses", group: "redaction", kind: SettingKind::Bool,
        label: "Hide street addresses",
        description: Some("Black out street addresses, postcodes and cities found by the name detector model. Needs text recognition."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ocr.enabled", "true")),
    },

    SettingDescriptor {
        key: "ocr.enabled", group: "ocr", kind: SettingKind::Bool,
        label: "Read text in screenshots",
        description: Some("Each kept screenshot is read on this PC. The text is stored encrypted and found by text search. When off, only window titles are searched and only password boxes are hidden."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "ocr.engine", group: "ocr", kind: SettingKind::Choice,
        label: "Engine",
        description: Some("BetterRecall OCR and PaddleOCR read many scripts and run on this PC. Windows uses the text recognition languages installed in Windows."),
        min: None, max: None, choices: CHOICES_OCR_ENGINE, warning: None,
        enabled_when: Some(("ocr.enabled", "true")),
    },
    SettingDescriptor {
        key: "ocr.languages", group: "ocr", kind: SettingKind::Text,
        label: "Languages",
        description: Some("\"auto\" uses your Windows display languages. Or list codes separated by commas, like \"en, ja, ru\"."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ocr.enabled", "true")),
    },
    SettingDescriptor {
        key: "ocr.device", group: "ocr", kind: SettingKind::Choice,
        label: "Device",
        description: Some("Where the text recognition model runs. Automatic keeps it off the CPU and your graphics cards when it can. If the chosen device fails, the CPU is used."),
        min: None, max: None, choices: CHOICES_OCR_DEV, warning: None,
        enabled_when: Some(("ocr.engine", "onnx")),
    },

    SettingDescriptor {
        key: "inference.embeddingModel", group: "index", kind: SettingKind::Choice,
        label: "Search model",
        description: Some("Changing the search model indexes your whole history again. A model that is not installed downloads after Save."),
        min: None, max: None, choices: engine_choice::CHOICES_EMBEDDING_MODEL, warning: None,
        enabled_when: None,
    },
    SettingDescriptor {
        key: "inference.runtime", group: "index", kind: SettingKind::Choice,
        label: "Runtime and device",
        description: Some("Where the search model runs. A choice that does not work on this PC falls back to Automatic."),
        min: None, max: None, choices: engine_choice::CHOICES_RUNTIME, warning: None,
        enabled_when: None,
    },
    SettingDescriptor {
        key: "index.dim", group: "index", kind: SettingKind::IntChoice,
        label: "Vector size",
        description: Some("Smaller vectors use less disk and search faster, with lower accuracy."),
        min: None, max: None, choices: CHOICES_INDEX_DIM,
        warning: Some("Lowering this shrinks stored vectors in place. Raising it applies to new captures only: older captures cannot be re-embedded unless keyframes are kept."),
        enabled_when: None,
    },
    SettingDescriptor {
        key: "index.weakMatchBelow", group: "index", kind: SettingKind::Double,
        label: "Label results below this score as weak matches (0 turns it off)",
        description: None,
        min: Some(0.0), max: Some(1.0), choices: &[], warning: None, enabled_when: None,
    },

    SettingDescriptor {
        key: "inference.device", group: "inference", kind: SettingKind::Choice,
        label: "Device",
        description: Some("Automatic uses the NPU, then the CPU. A GPU is used only when you pick it or there is no NPU."),
        min: None, max: None, choices: CHOICES_INF_DEV, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "inference.gpuAdapter", group: "inference", kind: SettingKind::Adapter,
        label: "Graphics card",
        description: Some("Which GPU to use when Device is GPU. Automatic uses the integrated GPU through OpenVINO when there is one, else the first graphics card."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("inference.device", "gpu")),
    },
    SettingDescriptor {
        key: "inference.laptopMode", group: "inference", kind: SettingKind::Choice,
        label: "Laptop without a graphics card",
        description: Some("Battery laptops with no graphics card. Chooses when background models use the iGPU; \"NPU, Windows OCR\" without an NPU indexes screens by text only."),
        min: None, max: None, choices: CHOICES_LAPTOP_MODE, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: AMD_EXPERIMENTAL_KEY, group: "inference", kind: SettingKind::Bool,
        label: "AMD NPU and GPU (Experimental)",
        description: Some("Runs AI models on an AMD NPU or GPU through Windows ML on Windows 11 24H2 or later. Not yet tested on AMD hardware."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "inference.modelDir", group: "inference", kind: SettingKind::Path,
        label: "Model folder",
        description: Some("Empty uses the BetterRecall data folder."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "inference.imageTokens", group: "inference", kind: SettingKind::IntChoice,
        label: "Image detail",
        description: Some("Tokens per image. Fewer is faster. Automatic uses the benchmark's pick for this PC."),
        min: None, max: None, choices: CHOICES_INF_TOKENS, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "inference.cpuThreads", group: "inference", kind: SettingKind::IntChoice,
        label: "CPU threads for background AI",
        description: Some("Auto uses the efficiency cores where the CPU has them, else the benchmark's pick, else a quarter of the logical processors."),
        min: None, max: None, choices: CHOICES_CPU_THREADS, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "inference.idleExitS", group: "inference", kind: SettingKind::Int,
        label: "Stop the model process after idle (seconds)",
        description: None,
        min: Some(10.0), max: Some(3600.0), choices: &[], warning: None, enabled_when: None,
    },

    SettingDescriptor {
        key: "governance.ecoQos", group: "governance", kind: SettingKind::Bool,
        label: "Efficiency mode",
        description: Some("Run at low priority in Windows efficiency mode."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "governance.deferCpuPercent", group: "governance", kind: SettingKind::Int,
        label: "Wait while CPU load is above (%)",
        description: None,
        min: Some(10.0), max: Some(100.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "governance.deferGpuPercent", group: "governance", kind: SettingKind::Int,
        label: "Wait while integrated GPU load is above (%)",
        description: None,
        min: Some(10.0), max: Some(100.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "governance.gpuYield", group: "governance", kind: SettingKind::Choice,
        label: "When another program runs AI on the GPU",
        description: Some("Programs that load CUDA, DirectML, OpenVINO or similar and use the graphics card (ComfyUI, Stable Diffusion, local LLMs) get it first: BetterRecall's models move off the GPU and come back a few minutes after the program stops."),
        min: None, max: None, choices: CHOICES_GPU_YIELD, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "governance.pauseOnBattery", group: "governance", kind: SettingKind::Bool,
        label: "Pause indexing on battery",
        description: None,
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },

    SettingDescriptor {
        key: "security.excludeOwnWindows", group: "security", kind: SettingKind::Bool,
        label: "Hide BetterRecall windows from capture",
        description: Some("Screenshots, recordings and screen sharing show these windows as empty."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "security.requireUnlock", group: "security", kind: SettingKind::Bool,
        label: "Require unlock to view history",
        description: None,
        min: None, max: None, choices: &[],
        warning: Some("When off, anyone using your signed-in session can search your history without unlocking it."),
        enabled_when: None,
    },
    SettingDescriptor {
        key: "security.foregroundRelockMin", group: "security", kind: SettingKind::IntChoice,
        label: "Relock while open after",
        description: Some("Time with no mouse or keyboard input while a BetterRecall window is open, even behind other programs."),
        min: None, max: None, choices: CHOICES_FG_RELOCK, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "security.backgroundRelockMin", group: "security", kind: SettingKind::IntChoice,
        label: "Relock after closing or minimizing",
        description: Some("Time after BetterRecall is closed to the tray or minimized. Instant locks as soon as you close or minimize it."),
        min: None, max: None, choices: CHOICES_BG_RELOCK, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "security.unlockTimeoutMin", group: "security", kind: SettingKind::Int,
        label: "MCP and command line stay unlocked for (minutes)",
        description: Some("After each unlock, AI apps and scripts can read your history this long, whether or not BetterRecall is in front."),
        min: Some(1.0), max: Some(1440.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "security.lockOnSessionLock", group: "security", kind: SettingKind::Bool,
        label: "Lock when the PC is locked",
        description: None,
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "security.memoryIsolation", group: "security", kind: SettingKind::Bool,
        label: "Memory isolation",
        description: Some("Blocks other programs from reading BetterRecall's memory and keeps it out of crash dumps."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "security.keyProtection", group: "security", kind: SettingKind::Choice,
        label: "Key protection",
        description: Some("How the encryption key is protected. Automatic picks the TPM when there is one. Without a TPM there is no security guarantee; a passphrase is the strongest choice then."),
        min: None, max: None, choices: CHOICES_KEY_PROT, warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "security.unlockMethod", group: "security", kind: SettingKind::Choice,
        label: "Unlock method",
        description: Some("How you open your history. A password works when Windows Hello is not set up."),
        min: None, max: None, choices: CHOICES_UNLOCK_METHOD,
        warning: Some("A password is less secure than Windows Hello. Set the password below before choosing it."),
        enabled_when: None,
    },

    SettingDescriptor {
        key: "ipc.enabled", group: "ipc", kind: SettingKind::Bool,
        label: "Allow scripts (IPC)",
        description: Some("Opens a local pipe for betterrecall.exe and other programs running as you."),
        min: None, max: None, choices: &[],
        warning: Some("Turning this on lets any program running as you ask BetterRecall about everything you have seen. Malware running as you could then ask questions instead of only stealing an encrypted file. Keep it off unless you need it, and check the audit log."),
        enabled_when: None,
    },
    SettingDescriptor {
        key: "mcp.enabled", group: "ipc", kind: SettingKind::Bool,
        label: "Allow AI assistants (MCP)",
        description: Some("Lets betterrecall-mcp.exe search your history for an assistant such as Claude Desktop."),
        min: None, max: None, choices: &[],
        warning: Some("Turning this on lets the connected AI assistant search your history. If the assistant uses a cloud model, it sends the results it reads to its provider. BetterRecall itself still makes no network connections."),
        enabled_when: None,
    },
    SettingDescriptor {
        key: "ipc.pipeName", group: "ipc", kind: SettingKind::Text,
        label: "Pipe name",
        description: Some("Letters, digits, dot, dash and underscore. Your user SID is added."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ipc.enabled", "true")),
    },
    SettingDescriptor {
        key: "ipc.allowClients", group: "ipc", kind: SettingKind::StringList,
        label: "Allowed programs",
        description: Some("Full paths. Empty allows any program running as you."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ipc.enabled", "true")),
    },
    SettingDescriptor {
        key: "ipc.allowControl", group: "ipc", kind: SettingKind::Bool,
        label: "Allow pause and resume",
        description: None,
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ipc.enabled", "true")),
    },
    SettingDescriptor {
        key: "ipc.allowPurge", group: "ipc", kind: SettingKind::Bool,
        label: "Allow deleting",
        description: Some("Needs pause and resume allowed."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ipc.allowControl", "true")),
    },
    SettingDescriptor {
        key: "ipc.maxPauseS", group: "ipc", kind: SettingKind::Int,
        label: "Longest pause (seconds)",
        description: None,
        min: Some(60.0), max: Some(604800.0), choices: &[], warning: None,
        enabled_when: Some(("ipc.allowControl", "true")),
    },
    SettingDescriptor {
        key: "ipc.allowThumbnails", group: "ipc", kind: SettingKind::Bool,
        label: "Allow previews",
        description: None,
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "ipc.requireUnlocked", group: "ipc", kind: SettingKind::Bool,
        label: "Require unlock",
        description: Some("Data requests fail while the store is locked."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "ipc.maxResults", group: "ipc", kind: SettingKind::Int,
        label: "Maximum results",
        description: None,
        min: Some(1.0), max: Some(200.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "ipc.defaultResults", group: "ipc", kind: SettingKind::Int,
        label: "Default results",
        description: None,
        min: Some(1.0), max: Some(200.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "ipc.maxResponseBytes", group: "ipc", kind: SettingKind::Int,
        label: "Maximum response size (bytes)",
        description: None,
        min: Some(4096.0), max: Some(1048576.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "ipc.maxSearchPerMinute", group: "ipc", kind: SettingKind::Int,
        label: "Searches per minute",
        description: Some("Per connection."),
        min: Some(1.0), max: Some(600.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "ipc.idleTimeoutS", group: "ipc", kind: SettingKind::Int,
        label: "Idle timeout (seconds)",
        description: None,
        min: Some(10.0), max: Some(3600.0), choices: &[], warning: None, enabled_when: None,
    },

    SettingDescriptor {
        key: "storage.minFreeGb", group: "storage", kind: SettingKind::Int,
        label: "Keep free on the data drive (GB)",
        description: Some("Below this, capture pauses, or the oldest captures are deleted when overwrite is on. 0 turns the check off."),
        min: Some(0.0), max: Some(10000.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "storage.maxGb", group: "storage", kind: SettingKind::Int,
        label: "Maximum size (GB)",
        description: Some("Stored captures (database and keyframes). Above this, capture pauses, or the oldest captures are deleted when overwrite is on."),
        min: Some(1.0), max: Some(20000.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "storage.overwrite", group: "storage", kind: SettingKind::Bool,
        label: "Overwrite oldest",
        description: Some("Instead of pausing, delete the oldest captures until there is room: in each day the smallest changes first, window and app switches last."),
        min: None, max: None, choices: &[],
        warning: Some("Old captures are deleted automatically to make room. They cannot be recovered."),
        enabled_when: None,
    },

    SettingDescriptor {
        key: "retention.days", group: "storage", kind: SettingKind::Int,
        label: "Keep captures for (days)",
        description: None,
        min: Some(1.0), max: Some(3650.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "retention.progressiveAfterDays", group: "storage", kind: SettingKind::Int,
        label: "Start thinning after (days)",
        description: Some("From this age, captures with the smallest change are deleted first, a little more each day. Window and app switches are kept. 0 turns thinning off."),
        min: Some(0.0), max: Some(3650.0), choices: &[], warning: None, enabled_when: None,
    },
    SettingDescriptor {
        key: "retention.progressiveOverDays", group: "storage", kind: SettingKind::Int,
        label: "Thin over (days)",
        description: Some("After this many more days only window and app switches are left, until the retention limit deletes them."),
        min: Some(1.0), max: Some(3650.0), choices: &[], warning: None, enabled_when: None,
    },

    SettingDescriptor {
        key: "log.level", group: "log", kind: SettingKind::Choice,
        label: "Log level",
        description: None,
        min: None, max: None, choices: CHOICES_LOG_LEVEL, warning: None, enabled_when: None,
    },

    SettingDescriptor {
        key: "ai.enabled", group: "ai", kind: SettingKind::Bool,
        label: "Cloud describe",
        description: Some("Show a Describe button for captures with an image."),
        min: None, max: None, choices: &[],
        warning: Some("BetterRecall's no-network guarantee holds only while this is off. Turning it on ends it: BetterRecall can then send a capture image to the AI provider when you press Send."),
        enabled_when: None,
    },
    SettingDescriptor {
        key: "ai.provider", group: "ai", kind: SettingKind::Choice,
        label: "Provider",
        description: Some("Which API the image is sent to."),
        min: None, max: None, choices: CHOICES_AI_PROVIDER, warning: None,
        enabled_when: Some(("ai.enabled", "true")),
    },
    SettingDescriptor {
        key: "ai.model", group: "ai", kind: SettingKind::Text,
        label: "Model",
        description: Some("Model id. Empty uses the provider default (gemini-3.8-flash, gpt-6-luna, claude-opus-5-5)."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")),
    },
    SettingDescriptor {
        key: "ai.endpoint", group: "ai", kind: SettingKind::Text,
        label: "Endpoint",
        description: Some("Empty uses the official endpoint. Must start with https://, or http:// on localhost for a local server."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")),
    },
    SettingDescriptor {
        key: "ai.share", group: "ai", kind: SettingKind::Choice,
        label: "Capture details to share",
        description: Some("What a chat may send about a capture. Sensitive details are redacted; an image is sent only after on-screen text reading has checked it."),
        min: None, max: None, choices: CHOICES_AI_SHARE, warning: None,
        enabled_when: Some(("ai.enabled", "true")),
    },
    SettingDescriptor {
        key: "ai.chatMaxHits", group: "ai", kind: SettingKind::Int,
        label: "Maximum captures per search",
        description: Some("Captures the chat may share per search call (1 to 20)."),
        min: Some(1.0), max: Some(20.0), choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")),
    },
    SettingDescriptor {
        key: "ai.chatMaxImages", group: "ai", kind: SettingKind::Int,
        label: "Maximum images per search",
        description: Some("Redacted images the chat may share per search call (0 to 8)."),
        min: Some(0.0), max: Some(8.0), choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")),
    },
    SettingDescriptor {
        key: "ai.dailyRequests", group: "ai", kind: SettingKind::Int,
        label: "Daily request limit",
        description: Some("0 means no limit; BetterRecall warns at 80% and stops at 100%."),
        min: Some(0.0), max: Some(100000.0), choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")),
    },
    SettingDescriptor {
        key: "ai.dailyTokens", group: "ai", kind: SettingKind::Int,
        label: "Daily token limit",
        description: Some("0 means no limit; BetterRecall warns at 80% and stops at 100%."),
        min: Some(0.0), max: Some(1000000000.0), choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")),
    },
    SettingDescriptor {
        key: "ai.chatHistory", group: "ai", kind: SettingKind::Bool,
        label: "Save chat history",
        description: Some("Keep chats in the encrypted store. Turning it off deletes saved chats."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")),
    },
    SettingDescriptor {
        key: "ai.fullImages", group: "ai", kind: SettingKind::Bool,
        label: "Full-size images",
        description: Some("Send the stored screenshot, up to 2048 px, instead of a 768 px one. It may show more of the screen and costs more tokens; the daily token limit still applies. Redaction still applies."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")),
    },
    SettingDescriptor {
        key: "ai.bypassPermissions", group: "ai", kind: SettingKind::Bool,
        label: "Bypass Permissions",
        description: Some("BetterRecall will not ask before sharing your history with the AI in chat. Images still ask. Turning it on needs Windows Hello or your unlock password."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")),
    },
];

pub fn find_descriptor(key: &str) -> Option<&'static SettingDescriptor> {
    ALL_SETTINGS
        .iter()
        .find(|d| d.key.eq_ignore_ascii_case(key))
}

pub fn descriptors_in_group(group: &str) -> impl Iterator<Item = &'static SettingDescriptor> {
    ALL_SETTINGS.iter().filter(move |d| d.group == group)
}

pub const AMD_EXPERIMENTAL_KEY: &str = "inference.amdExperimental";

pub fn has_amd_gpu(gpus: &[GpuInfo]) -> bool {
    gpus.iter()
        .any(|g| g.vendor.trim().eq_ignore_ascii_case("AMD"))
}

pub fn amd_setting_shown(amd_hardware: Option<bool>, on: bool) -> bool {
    on || amd_hardware != Some(false)
}

pub const AMD_PCI_VENDOR: u32 = 0x1002;

pub fn amd_adapter_present() -> bool {
    static PRESENT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PRESENT.get_or_init(|| adapter_vendors().contains(&AMD_PCI_VENDOR))
}

#[cfg(windows)]
fn adapter_vendors() -> Vec<u32> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    let mut out = Vec::new();
    // SAFETY: CreateDXGIFactory1 has no pointer preconditions and returns a fresh DXGI factory.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return out;
    };
    let mut i = 0u32;
    // SAFETY: `factory` is a live IDXGIFactory1.
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
        i += 1;
        // SAFETY: `adapter` is a live IDXGIAdapter1 returned by EnumAdapters1.
        if let Ok(d) = unsafe { adapter.GetDesc1() } {
            out.push(d.VendorId);
        }
    }
    out
}

#[cfg(not(windows))]
fn adapter_vendors() -> Vec<u32> {
    Vec::new()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmdNoteLevel {
    Info,
    Ready,
    Warning,
    Error,
}

pub fn amd_ep_note(st: Option<&br_contracts::AmdEpStatus>, on: bool) -> Option<(AmdNoteLevel, String)> {
    if !on {
        return None;
    }
    let st = st?;
    let detail = st.detail.as_deref().map(str::trim).filter(|d| !d.is_empty());
    Some(match st.state.as_str() {
        br_contracts::AMD_EP_DOWNLOADING => (
            AmdNoteLevel::Info,
            tr("Downloading the AMD driver from Windows.").to_string(),
        ),
        br_contracts::AMD_EP_DOWNLOADED => (
            AmdNoteLevel::Ready,
            tr("AMD driver downloaded. BetterRecall uses it after its AI worker restarts.").to_string(),
        ),
        br_contracts::AMD_EP_READY => (AmdNoteLevel::Ready, tr("AMD driver ready.").to_string()),
        br_contracts::AMD_EP_FAILED => (
            AmdNoteLevel::Error,
            match detail {
                Some(d) => trf("AMD driver download failed: {0}", &[&d]),
                None => tr("AMD driver download failed.").to_string(),
            },
        ),
        br_contracts::AMD_EP_UNSUPPORTED => (
            AmdNoteLevel::Warning,
            tr("AMD support needs Windows 11 24H2 or later.").to_string(),
        ),
        br_contracts::AMD_EP_UNAVAILABLE => (
            AmdNoteLevel::Warning,
            tr("Windows offers no AMD driver for this PC.").to_string(),
        ),
        _ => return None,
    })
}

pub fn adapter_choices(gpus: &[GpuInfo]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for g in gpus {
        let name = g.name.trim();
        if name.is_empty()
            || g.vendor.eq_ignore_ascii_case("0x1414")
            || name.to_ascii_lowercase().contains("basic render")
        {
            continue;
        }
        if seen.insert(name.to_string()) {
            out.push(name.to_string());
        }
    }
    out
}

fn get_setting_gate_value(s: &Settings, key: &str) -> String {
    if let Some(b) = s.get_bool(key) {
        return if b { "true" } else { "false" }.to_string();
    }
    get_string(s, key)
}

pub fn get_bool(s: &Settings, key: &str) -> bool {
    s.get_bool(key).unwrap_or(false)
}

pub fn set_bool(s: &mut Settings, key: &str, v: bool) {
    match key {
        "capture.enabled" => s.capture.enabled = v,
        "capture.eventTriggers" => s.capture.event_triggers = v,
        "capture.pauseOnFullscreen" => s.capture.pause_on_fullscreen = v,
        "keyframes.enabled" => s.keyframes.enabled = v,
        "replay.enabled" => s.replay.enabled = v,
        "replay.audio" => s.replay.audio = v,
        "replay.duringFullscreen" => s.replay.during_fullscreen = v,
        "replay.encryptExports" => s.replay.encrypt_exports = v,
        "replay.notify" => s.replay.notify = v,
        "replay.searchable" => s.replay.searchable = v,
        "audio.system" => s.audio.system = v,
        "audio.mic" => s.audio.mic = v,
        "privacy.browserBadgeDetection" => s.privacy.browser_badge_detection = v,
        "privacy.honorDisplayAffinity" => s.privacy.honor_display_affinity = v,
        "privacy.pauseOnLock" => s.privacy.pause_on_lock = v,
        "privacy.nsfwFilter" => s.privacy.nsfw_filter = v,
        "privacy.recordSite" => s.privacy.record_site = v,
        "privacy.searchHistory" => s.privacy.search_history = v,
        "privacy.redactPasswords" => s.privacy.redact_passwords = v,
        "privacy.redactCards" => s.privacy.redact_cards = v,
        "privacy.redactIds" => s.privacy.redact_ids = v,
        "privacy.redactBirthDates" => s.privacy.redact_birth_dates = v,
        "privacy.redactEmails" => s.privacy.redact_emails = v,
        "privacy.redactPhones" => s.privacy.redact_phones = v,
        "privacy.redactNames" => s.privacy.redact_names = v,
        "privacy.redactAddresses" => s.privacy.redact_addresses = v,
        "ocr.enabled" => s.ocr.enabled = v,
        "inference.fake" => s.inference.fake = v,
        "inference.amdExperimental" => s.inference.amd_experimental = v,
        "governance.ecoQos" => s.governance.eco_qos = v,
        "governance.pauseOnBattery" => s.governance.pause_on_battery = v,
        "security.excludeOwnWindows" => s.security.exclude_own_windows = v,
        "security.requireUnlock" => s.security.require_unlock = v,
        "security.lockOnSessionLock" => s.security.lock_on_session_lock = v,
        "security.osIntegrity" => s.security.os_integrity = v,
        "security.memoryIsolation" => s.security.memory_isolation = v,
        "ipc.enabled" => s.ipc.enabled = v,
        "mcp.enabled" => s.mcp.enabled = v,
        "ipc.allowControl" => s.ipc.allow_control = v,
        "ipc.allowPurge" => s.ipc.allow_purge = v,
        "ipc.allowThumbnails" => s.ipc.allow_thumbnails = v,
        "ipc.requireUnlocked" => s.ipc.require_unlocked = v,
        "storage.overwrite" => s.storage.overwrite = v,
        "ui.searchAlwaysOnTop" => s.ui.search_always_on_top = v,
        "ui.startMinimized" => s.ui.start_minimized = v,
        "ai.enabled" => s.ai.enabled = v,
        "ai.chatHistory" => s.ai.chat_history = v,
        "ai.fullImages" => s.ai.full_images = v,
        "ai.bypassPermissions" => s.ai.bypass_permissions = v,
        "mcp.fullImages" => s.mcp.full_images = v,
        "mcp.bypassPermissions" => s.mcp.bypass_permissions = v,
        k if k.starts_with("mcp.tools.") => {
            s.mcp.tools.insert(k["mcp.tools.".len()..].to_string(), v);
        }
        "update.auto" => s.update.auto = v,
        _ => {}
    }
}

pub fn get_int(s: &Settings, key: &str) -> i64 {
    match key {
        "capture.intervalMs" => i64::from(s.capture.interval_ms),
        "capture.maxWidth" => i64::from(s.capture.max_width),
        "capture.dhashThreshold" => i64::from(s.capture.dhash_threshold),
        "keyframes.quality" => i64::from(s.keyframes.quality),
        "keyframes.thumbCacheMb" => i64::from(s.keyframes.thumb_cache_mb),
        "replay.seconds" => i64::from(s.replay.seconds),
        "replay.fps" => i64::from(s.replay.fps),
        "replay.scalePercent" => i64::from(s.replay.scale_percent),
        "replay.bitrateKbps" => i64::from(s.replay.bitrate_kbps),
        "replay.sampleSeconds" => i64::from(s.replay.sample_seconds),
        "audio.maxSegmentS" => i64::from(s.audio.max_segment_s),
        "privacy.panicPurgeMinutes" => i64::from(s.privacy.panic_purge_minutes),
        "privacy.searchHistoryMax" => i64::from(s.privacy.search_history_max),
        "index.dim" => i64::from(s.index.dim),
        "inference.imageTokens" => i64::from(s.inference.image_tokens),
        "inference.idleExitS" => i64::from(s.inference.idle_exit_s),
        "inference.cpuThreads" => i64::from(s.inference.cpu_threads),
        "governance.deferCpuPercent" => i64::from(s.governance.defer_cpu_percent),
        "governance.deferGpuPercent" => i64::from(s.governance.defer_gpu_percent),
        "security.unlockTimeoutMin" => i64::from(s.security.unlock_timeout_min),
        "security.foregroundRelockMin" => i64::from(s.security.foreground_relock_min),
        "security.backgroundRelockMin" => i64::from(s.security.background_relock_min),
        "ipc.maxPauseS" => i64::from(s.ipc.max_pause_s),
        "ipc.maxResults" => i64::from(s.ipc.max_results),
        "ipc.defaultResults" => i64::from(s.ipc.default_results),
        "ipc.maxResponseBytes" => i64::from(s.ipc.max_response_bytes),
        "ipc.maxSearchPerMinute" => i64::from(s.ipc.max_search_per_minute),
        "ipc.idleTimeoutS" => i64::from(s.ipc.idle_timeout_s),
        "storage.minFreeGb" => i64::from(s.storage.min_free_gb),
        "storage.maxGb" => i64::from(s.storage.max_gb),
        "retention.days" => i64::from(s.retention.days),
        "retention.progressiveAfterDays" => i64::from(s.retention.progressive_after_days),
        "retention.progressiveOverDays" => i64::from(s.retention.progressive_over_days),
        "ai.chatMaxHits" => i64::from(s.ai.chat_max_hits),
        "ai.chatMaxImages" => i64::from(s.ai.chat_max_images),
        "ai.dailyRequests" => i64::from(s.ai.daily_requests),
        "ai.dailyTokens" => s.ai.daily_tokens,
        _ => 0,
    }
}

pub fn set_int(s: &mut Settings, key: &str, v: i64) {
    match key {
        "capture.intervalMs" => s.capture.interval_ms = v as i32,
        "capture.maxWidth" => s.capture.max_width = v as i32,
        "capture.dhashThreshold" => s.capture.dhash_threshold = v as i32,
        "keyframes.quality" => s.keyframes.quality = v as i32,
        "keyframes.thumbCacheMb" => s.keyframes.thumb_cache_mb = v as i32,
        "replay.seconds" => s.replay.seconds = v as i32,
        "replay.fps" => s.replay.fps = v as i32,
        "replay.scalePercent" => s.replay.scale_percent = v as i32,
        "replay.bitrateKbps" => s.replay.bitrate_kbps = v as i32,
        "replay.sampleSeconds" => s.replay.sample_seconds = v as i32,
        "audio.maxSegmentS" => s.audio.max_segment_s = v as i32,
        "privacy.panicPurgeMinutes" => s.privacy.panic_purge_minutes = v as i32,
        "privacy.searchHistoryMax" => s.privacy.search_history_max = v as i32,
        "index.dim" => s.index.dim = v as i32,
        "inference.imageTokens" => s.inference.image_tokens = v as i32,
        "inference.idleExitS" => s.inference.idle_exit_s = v as i32,
        "inference.cpuThreads" => s.inference.cpu_threads = v as i32,
        "governance.deferCpuPercent" => s.governance.defer_cpu_percent = v as i32,
        "governance.deferGpuPercent" => s.governance.defer_gpu_percent = v as i32,
        "security.unlockTimeoutMin" => s.security.unlock_timeout_min = v as i32,
        "security.foregroundRelockMin" => s.security.foreground_relock_min = v as i32,
        "security.backgroundRelockMin" => s.security.background_relock_min = v as i32,
        "ipc.maxPauseS" => s.ipc.max_pause_s = v as i32,
        "ipc.maxResults" => s.ipc.max_results = v as i32,
        "ipc.defaultResults" => s.ipc.default_results = v as i32,
        "ipc.maxResponseBytes" => s.ipc.max_response_bytes = v as i32,
        "ipc.maxSearchPerMinute" => s.ipc.max_search_per_minute = v as i32,
        "ipc.idleTimeoutS" => s.ipc.idle_timeout_s = v as i32,
        "storage.minFreeGb" => s.storage.min_free_gb = v as i32,
        "storage.maxGb" => s.storage.max_gb = v as i32,
        "retention.days" => s.retention.days = v as i32,
        "retention.progressiveAfterDays" => s.retention.progressive_after_days = v as i32,
        "retention.progressiveOverDays" => s.retention.progressive_over_days = v as i32,
        "ai.chatMaxHits" => s.ai.chat_max_hits = v as i32,
        "ai.chatMaxImages" => s.ai.chat_max_images = v as i32,
        "ai.dailyRequests" => s.ai.daily_requests = v as i32,
        "ai.dailyTokens" => s.ai.daily_tokens = v,
        _ => {}
    }
}

pub fn get_double(s: &Settings, key: &str) -> f64 {
    match key {
        "capture.dirtyMinPercent" => s.capture.dirty_min_percent,
        "privacy.nsfwThreshold" => s.privacy.nsfw_threshold,
        "index.weakMatchBelow" => s.index.weak_match_below,
        _ => 0.0,
    }
}

pub fn set_double(s: &mut Settings, key: &str, v: f64) {
    match key {
        "capture.dirtyMinPercent" => s.capture.dirty_min_percent = v,
        "privacy.nsfwThreshold" => s.privacy.nsfw_threshold = v,
        "index.weakMatchBelow" => s.index.weak_match_below = v,
        _ => {}
    }
}

pub fn get_string(s: &Settings, key: &str) -> String {
    match key {
        "ui.theme" => s.ui.theme.clone(),
        "ui.catppuccinAccent" => s.ui.catppuccin_accent.clone(),
        "ui.language" => s.ui.language.clone(),
        "keyframes.format" => s.keyframes.format.clone(),
        "replay.layout" => s.replay.layout.clone(),
        "replay.resolution" => s.replay.resolution.clone(),
        "replay.encoder" => s.replay.encoder.clone(),
        "replay.encoderAdapter" => s.replay.encoder_adapter.clone(),
        "replay.exportDir" => s.replay.export_dir.clone(),
        "audio.language" => s.audio.language.clone(),
        "audio.whisperModel" => s.audio.whisper_model.clone(),
        "privacy.nsfwDevice" => s.privacy.nsfw_device.clone(),
        "privacy.nsfwLevel" => s.privacy.nsfw_level.clone(),
        "privacy.nsfwPrecision" => s.privacy.nsfw_precision.clone(),
        "inference.embeddingModel" => s.inference.embedding_model.clone(),
        "inference.runtime" => engine_choice::runtime_pair_value(&s.inference.runtime, &s.inference.device),
        "privacy.nsfwGpuAdapter" => s.privacy.nsfw_gpu_adapter.clone(),
        "ocr.engine" => s.ocr.engine.clone(),
        "ocr.languages" => s.ocr.languages.clone(),
        "ocr.device" => s.ocr.device.clone(),
        "ocr.model" => s.ocr.model.clone(),
        "ocr.precision" => s.ocr.precision.clone(),
        "inference.device" => s.inference.device.clone(),
        "inference.embeddingPrecision" => s.inference.embedding_precision.clone(),
        "inference.gpuAdapter" => s.inference.gpu_adapter.clone(),
        "inference.modelDir" => s.inference.model_dir.clone(),
        "inference.edition" => s.inference.edition.clone(),
        "inference.laptopMode" => s.inference.laptop_mode.clone(),
        "governance.gpuYield" => s.governance.gpu_yield.clone(),
        "performance.mode" => s.performance.mode.clone(),
        "performance.batteryMode" => s.performance.battery_mode.clone(),
        "security.keyProtection" => s.security.key_protection.clone(),
        "security.unlockMethod" => s.security.unlock_method.clone(),
        "ipc.pipeName" => s.ipc.pipe_name.clone(),
        "log.level" => s.log.level.clone(),
        "ai.provider" => s.ai.provider.clone(),
        "ai.model" => s.ai.model.clone(),
        "ai.endpoint" => s.ai.endpoint.clone(),
        "ai.share" => s.ai.share.clone(),
        _ => String::new(),
    }
}

pub fn set_string(s: &mut Settings, key: &str, v: String) {
    match key {
        "ui.theme" => s.ui.theme = v,
        "ui.catppuccinAccent" => s.ui.catppuccin_accent = v,
        "ui.language" => s.ui.language = v,
        "keyframes.format" => s.keyframes.format = v,
        "replay.layout" => s.replay.layout = v,
        "replay.resolution" => s.replay.resolution = v,
        "replay.encoder" => s.replay.encoder = v,
        "replay.encoderAdapter" => s.replay.encoder_adapter = v,
        "replay.exportDir" => s.replay.export_dir = v,
        "audio.language" => s.audio.language = v,
        "audio.whisperModel" => s.audio.whisper_model = v,

        "privacy.nsfwDevice" => s.privacy.nsfw_device = v,
        "privacy.nsfwLevel" => s.privacy.nsfw_level = v,
        "privacy.nsfwPrecision" => s.privacy.nsfw_precision = v,
        "inference.embeddingModel" => s.inference.embedding_model = v,
        "inference.runtime" => {
            let (runtime, device) = engine_choice::split_runtime_pair(&v);
            s.inference.runtime = runtime;
            s.inference.device = device.unwrap_or_else(|| "auto".to_string());
        }
        "privacy.nsfwGpuAdapter" => s.privacy.nsfw_gpu_adapter = v,
        "ocr.engine" => s.ocr.engine = v,
        "ocr.languages" => s.ocr.languages = v,
        "ocr.device" => s.ocr.device = v,
        "ocr.model" => s.ocr.model = v,
        "ocr.precision" => s.ocr.precision = v,
        "inference.device" => {
            s.inference.device = v;
            let pair = br_contracts::InferenceSettings {
                runtime: s.inference.runtime.clone(),
                device: s.inference.device.clone(),
                ..Default::default()
            };
            if !br_contracts::settings::valid_runtime_pair(&pair) {
                s.inference.runtime = "auto".to_string();
            }
        }
        "inference.embeddingPrecision" => s.inference.embedding_precision = v,
        "inference.gpuAdapter" => s.inference.gpu_adapter = v,
        "inference.modelDir" => s.inference.model_dir = v,
        "inference.edition" => s.inference.edition = v,
        "inference.laptopMode" => s.inference.laptop_mode = v,
        "governance.gpuYield" => s.governance.gpu_yield = v,
        "performance.mode" => s.performance.mode = v,
        "performance.batteryMode" => s.performance.battery_mode = v,
        "security.keyProtection" => s.security.key_protection = v,
        "security.unlockMethod" => s.security.unlock_method = v,
        "ipc.pipeName" => s.ipc.pipe_name = v,
        "log.level" => s.log.level = v,
        "ai.provider" => s.ai.provider = v,
        "ai.model" => s.ai.model = v,
        "ai.endpoint" => s.ai.endpoint = v,
        "ai.share" => s.ai.share = v,
        _ => {}
    }
}

pub fn get_string_list(s: &Settings, key: &str) -> Vec<String> {
    match key {
        "privacy.denyProcesses" => s.privacy.deny_processes.clone(),
        "privacy.denyPathPrefixes" => s.privacy.deny_path_prefixes.clone(),
        "privacy.denyTitlePatterns" => s.privacy.deny_title_patterns.clone(),
        "ipc.allowClients" => s.ipc.allow_clients.clone(),
        _ => Vec::new(),
    }
}

pub fn set_string_list(s: &mut Settings, key: &str, v: Vec<String>) {
    match key {
        "privacy.denyProcesses" => s.privacy.deny_processes = v,
        "privacy.denyPathPrefixes" => s.privacy.deny_path_prefixes = v,
        "privacy.denyTitlePatterns" => s.privacy.deny_title_patterns = v,
        "ipc.allowClients" => s.ipc.allow_clients = v,
        _ => {}
    }
}

pub fn get_int_list(s: &Settings, key: &str) -> Vec<i32> {
    match key {
        "capture.monitors" => s.capture.monitors.clone(),
        _ => Vec::new(),
    }
}

pub fn set_int_list(s: &mut Settings, key: &str, v: Vec<i32>) {
    if key == "capture.monitors" {
        s.capture.monitors = v;
    }
}

pub fn format_setting_for_input(s: &Settings, d: &SettingDescriptor) -> String {
    match d.kind {
        SettingKind::Int => get_int(s, d.key).to_string(),
        SettingKind::Double => format!("{:.2}", get_double(s, d.key)),
        SettingKind::Text | SettingKind::Path | SettingKind::Adapter => get_string(s, d.key),
        SettingKind::IntList => get_int_list(s, d.key)
            .into_iter()
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    }
}

pub fn is_absolute_windows_path(p: &str) -> bool {
    let trimmed = p.trim();
    if trimmed.is_empty() {
        return false;
    }
    let bytes = trimmed.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let unc = trimmed.starts_with(r"\\") && trimmed.len() >= 4;
    if !(drive || unc || Path::new(trimmed).is_absolute()) {
        return false;
    }
    !trimmed
        .chars()
        .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
}

fn is_valid_audio_lang(v: &str) -> bool {
    v == "auto" || ((2..=3).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_lowercase()))
}

fn is_valid_ocr_langs(v: &str) -> bool {
    if v == "auto" {
        return true;
    }
    let parts: Vec<&str> = v.split(',').map(str::trim).collect();
    if parts.is_empty() || parts.len() > 16 {
        return false;
    }
    parts.into_iter().all(|tok| {
        let mut segs = tok.split('-');
        let Some(base) = segs.next() else {
            return false;
        };
        let base_ok =
            (2..=3).contains(&base.len()) && base.bytes().all(|b| b.is_ascii_lowercase());
        if !base_ok {
            return false;
        }
        match segs.next() {
            None => true,
            Some(region) => {
                segs.next().is_none()
                    && (2..=4).contains(&region.len())
                    && region.bytes().all(|b| b.is_ascii_alphabetic())
            }
        }
    })
}

fn is_valid_pipe_name(v: &str) -> bool {
    if v.is_empty() || v.len() > 64 {
        return false;
    }
    if !v
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    let lower = v.to_ascii_lowercase();
    !(lower.starts_with("betterrecall.ui")
        || lower.starts_with("betterrecall.mcp")
        || lower.starts_with("betterrecall.worker"))
}

fn is_valid_ai_model(v: &str) -> bool {
    if v.is_empty() {
        return true;
    }
    let bytes = v.as_bytes();
    bytes.len() <= 128
        && bytes[0].is_ascii_alphanumeric()
        && bytes.iter().all(|&b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'@' | b'-')
        })
}

fn is_valid_ai_endpoint(v: &str) -> bool {
    if v.is_empty() {
        return true;
    }
    if v.chars().any(char::is_whitespace) {
        return false;
    }
    if v.starts_with("https://") && v.len() > "https://".len() {
        return true;
    }
    for prefix in [
        "http://localhost",
        "http://127.0.0.1",
        "http://[::1]",
    ] {
        if let Some(rest) = v.strip_prefix(prefix) {
            if rest.is_empty() || rest.starts_with('/') {
                return true;
            }
            if let Some(after_colon) = rest.strip_prefix(':') {
                let port_end = after_colon
                    .find('/')
                    .unwrap_or(after_colon.len());
                let port = &after_colon[..port_end];
                if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
                    return true;
                }
            }
        }
    }
    false
}

pub fn validate_descriptor(
    d: &SettingDescriptor,
    s: &Settings,
    raw_override: Option<&str>,
) -> Option<String> {
    let ok = match d.kind {
        SettingKind::ReadOnlyBool | SettingKind::Bool => true,
        SettingKind::Int => {
            let n = if let Some(raw) = raw_override {
                match raw.trim().parse::<i64>() {
                    Ok(v) => v as f64,
                    Err(_) => return Some(d.inline_error()),
                }
            } else {
                get_int(s, d.key) as f64
            };
            let in_range = d.min.is_none_or(|lo| n >= lo) && d.max.is_none_or(|hi| n <= hi);
            let extra = if d.key == "ipc.defaultResults" {
                (n as i64) <= get_int(s, "ipc.maxResults")
            } else {
                true
            };
            in_range && extra
        }
        SettingKind::Double => {
            let x = if let Some(raw) = raw_override {
                match raw.trim().parse::<f64>() {
                    Ok(v) if v.is_finite() => v,
                    _ => return Some(d.inline_error()),
                }
            } else {
                get_double(s, d.key)
            };
            d.min.is_none_or(|lo| x >= lo) && d.max.is_none_or(|hi| x <= hi)
        }
        SettingKind::Choice => {
            let v = get_string(s, d.key);
            d.choices.iter().any(|c| c.value == v)
        }
        SettingKind::IntChoice => {
            let v = get_int(s, d.key).to_string();
            d.choices.iter().any(|c| c.value == v)
        }
        SettingKind::Adapter => {
            let v = get_string(s, d.key);
            let len = v.trim().len();
            (1..=256).contains(&len)
        }
        SettingKind::Text => {
            let v = raw_override
                .map(|r| r.trim().to_string())
                .unwrap_or_else(|| get_string(s, d.key));
            match d.key {
                "audio.language" => is_valid_audio_lang(&v),
                "ocr.languages" => is_valid_ocr_langs(&v),
                "ipc.pipeName" => is_valid_pipe_name(&v),
                "ai.model" => is_valid_ai_model(&v),
                "ai.endpoint" => is_valid_ai_endpoint(&v),
                _ => true,
            }
        }
        SettingKind::Path => {
            let v = raw_override
                .map(|r| r.trim().to_string())
                .unwrap_or_else(|| get_string(s, d.key));
            v.is_empty() || is_absolute_windows_path(&v)
        }
        SettingKind::StringList => {
            let list = get_string_list(s, d.key);
            list.iter().all(|e| {
                !e.trim().is_empty()
                    && (d.key != "ipc.allowClients" || is_absolute_windows_path(e))
            })
        }
        SettingKind::IntList => {
            if let Some(raw) = raw_override {
                let mut ok_all = true;
                for tok in raw.split([',', ' ', ';']).filter(|t| !t.is_empty()) {
                    match tok.parse::<i32>() {
                        Ok(n) => {
                            let nf = f64::from(n);
                            if !(d.min.is_none_or(|lo| nf >= lo)
                                && d.max.is_none_or(|hi| nf <= hi))
                            {
                                ok_all = false;
                            }
                        }
                        Err(_) => ok_all = false,
                    }
                }
                ok_all
            } else {
                get_int_list(s, d.key).into_iter().all(|n| {
                    let nf = f64::from(n);
                    d.min.is_none_or(|lo| nf >= lo) && d.max.is_none_or(|hi| nf <= hi)
                })
            }
        }
    };
    if ok { None } else { Some(d.inline_error()) }
}

pub fn copy_setting(from: &Settings, to: &mut Settings, d: &SettingDescriptor) {
    match d.kind {
        SettingKind::ReadOnlyBool => {}
        SettingKind::Bool => set_bool(to, d.key, get_bool(from, d.key)),
        SettingKind::Int | SettingKind::IntChoice => set_int(to, d.key, get_int(from, d.key)),
        SettingKind::Double => set_double(to, d.key, get_double(from, d.key)),
        SettingKind::Choice | SettingKind::Text | SettingKind::Path | SettingKind::Adapter => {
            set_string(to, d.key, get_string(from, d.key));
        }
        SettingKind::StringList => set_string_list(to, d.key, get_string_list(from, d.key)),
        SettingKind::IntList => set_int_list(to, d.key, get_int_list(from, d.key)),
    }
}

pub fn agent_invalid_key(message: &str) -> Option<&str> {
    for template in [tr("Invalid value for {0}."), "Invalid value for {0}."] {
        if let Some((head, tail)) = template.split_once("{0}")
            && let Some(rest) = message.strip_prefix(head)
            && let Some(key) = rest.strip_suffix(tail)
            && !key.is_empty()
            && !key.contains(' ')
        {
            return Some(key);
        }
    }
    crate::mock::AgentErrors::invalid_key(Some(message))
}

#[derive(Debug, Clone)]
pub struct SettingsEditor {
    pub original: Settings,
    pub working: Settings,
    pub raw_inputs: HashMap<&'static str, String>,
    pub errors: HashMap<&'static str, String>,
    pub pinned: Vec<&'static str>,
}

impl SettingsEditor {
    pub fn new(settings: Settings) -> Self {
        Self {
            original: settings.clone(),
            working: settings,
            raw_inputs: HashMap::new(),
            errors: HashMap::new(),
            pinned: Vec::new(),
        }
    }

    pub fn load(&mut self, settings: Settings) {
        self.original = settings.clone();
        self.working = settings;
        self.raw_inputs.clear();
        self.errors.clear();
        self.pinned.clear();
    }

    pub fn discard(&mut self) {
        self.working = self.original.clone();
        self.raw_inputs.clear();
        self.errors.clear();
        self.pinned.clear();
    }

    fn pin_mode_key(&mut self, key: &'static str) {
        if !br_contracts::performance::MODE_KEYS.contains(&key) {
            return;
        }
        if !self.pinned.contains(&key) {
            self.pinned.push(key);
        }
        if !self.working.performance.custom.iter().any(|c| c == key) {
            self.working.performance.custom.push(key.to_string());
        }
    }

    pub fn refresh(&mut self, fresh: Settings) -> Vec<&'static str> {
        let pending = self.changed_keys();
        let ocr_model_pending = self.original.ocr.model != self.working.ocr.model;
        let old_working = std::mem::replace(&mut self.working, fresh.clone());
        self.original = fresh;
        for key in &pending {
            if let Some(d) = find_descriptor(key) {
                copy_setting(&old_working, &mut self.working, d);
            }
        }
        if ocr_model_pending {
            self.working.ocr.model = old_working.ocr.model;
        }
        self.errors.retain(|k, _| pending.contains(k));
        let pinned = std::mem::take(&mut self.pinned);
        for key in pinned.into_iter().filter(|k| pending.contains(k)) {
            self.pin_mode_key(key);
        }
        pending
    }

    pub fn note_agent_error(&mut self, message: &str) -> Option<&'static str> {
        let key = agent_invalid_key(message)?;
        let d = find_descriptor(key)?;
        self.errors.insert(d.key, d.inline_error());
        Some(d.key)
    }

    pub fn set_bool(&mut self, key: &'static str, v: bool) {
        set_bool(&mut self.working, key, v);
        self.pin_mode_key(key);
        self.revalidate_key(key);
    }

    pub fn set_choice(&mut self, key: &'static str, v: String) {
        self.pin_mode_key(key);
        if let Some(d) = find_descriptor(key) {
            if d.kind == SettingKind::IntChoice {
                if let Ok(n) = v.parse::<i64>() {
                    set_int(&mut self.working, key, n);
                }
            } else {
                set_string(&mut self.working, key, v);
            }
        }
        self.revalidate_key(key);
    }

    pub fn set_ocr_engine(&mut self, engine: &'static str, model: Option<&'static str>) {
        set_string(&mut self.working, "ocr.engine", engine.to_string());
        if let Some(m) = model {
            set_string(&mut self.working, "ocr.model", m.to_string());
        }
        self.revalidate_key("ocr.engine");
    }

    pub fn set_raw_text(&mut self, key: &'static str, text: String) {
        let Some(d) = find_descriptor(key) else {
            return;
        };
        let trimmed = text.trim();
        self.pin_mode_key(d.key);
        match d.kind {
            SettingKind::Int => {
                if let Ok(n) = trimmed.parse::<i64>() {
                    set_int(&mut self.working, key, n);
                    self.raw_inputs.remove(key);
                } else {
                    self.raw_inputs.insert(key, text);
                }
            }
            SettingKind::Double => {
                if let Ok(x) = trimmed.parse::<f64>()
                    && x.is_finite()
                {
                    let rounded = (x * 10_000.0).round() / 10_000.0;
                    set_double(&mut self.working, key, rounded);
                    self.raw_inputs.remove(key);
                } else {
                    self.raw_inputs.insert(key, text);
                }
            }
            SettingKind::Text | SettingKind::Path | SettingKind::Adapter => {
                set_string(&mut self.working, key, trimmed.to_string());
                self.raw_inputs.remove(key);
            }
            SettingKind::IntList => {
                let mut parsed = Vec::new();
                let mut all_ok = true;
                for tok in trimmed.split([',', ' ', ';']).filter(|t| !t.is_empty()) {
                    match tok.parse::<i32>() {
                        Ok(n) => parsed.push(n),
                        Err(_) => all_ok = false,
                    }
                }
                if all_ok {
                    set_int_list(&mut self.working, key, parsed);
                    self.raw_inputs.remove(key);
                } else {
                    self.raw_inputs.insert(key, text);
                }
            }
            _ => {}
        }
        self.revalidate_key(key);
        if key == "ipc.maxResults" {
            self.revalidate_key("ipc.defaultResults");
        }
    }

    pub fn set_string_list(&mut self, key: &'static str, items: Vec<String>) {
        set_string_list(&mut self.working, key, items);
        self.pin_mode_key(key);
        self.revalidate_key(key);
    }

    fn revalidate_key(&mut self, key: &'static str) {
        if let Some(d) = find_descriptor(key) {
            let raw = self.raw_inputs.get(key).map(String::as_str);
            if let Some(err) = validate_descriptor(d, &self.working, raw) {
                self.errors.insert(d.key, err);
            } else {
                self.errors.remove(d.key);
            }
        }
    }

    pub fn changed_keys(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        for d in ALL_SETTINGS {
            if d.kind == SettingKind::ReadOnlyBool {
                continue;
            }
            if self.raw_inputs.contains_key(d.key) {
                out.push(d.key);
                continue;
            }
            let same = match d.kind {
                SettingKind::Bool => get_bool(&self.original, d.key) == get_bool(&self.working, d.key),
                SettingKind::Int | SettingKind::IntChoice => {
                    get_int(&self.original, d.key) == get_int(&self.working, d.key)
                }
                SettingKind::Double => {
                    (get_double(&self.original, d.key) - get_double(&self.working, d.key)).abs()
                        < 1e-6
                }
                SettingKind::Choice
                | SettingKind::Text
                | SettingKind::Path
                | SettingKind::Adapter => {
                    get_string(&self.original, d.key) == get_string(&self.working, d.key)
                        && (d.key != "ocr.engine"
                            || self.original.ocr.model == self.working.ocr.model)
                }
                SettingKind::StringList => {
                    get_string_list(&self.original, d.key) == get_string_list(&self.working, d.key)
                }
                SettingKind::IntList => {
                    get_int_list(&self.original, d.key) == get_int_list(&self.working, d.key)
                }
                SettingKind::ReadOnlyBool => true,
            };
            if !same || self.pinned.contains(&d.key) {
                out.push(d.key);
            }
        }
        out
    }

    pub fn is_key_changed(&self, key: &str) -> bool {
        self.changed_keys().contains(&key)
    }

    pub fn validate_all_changed(&mut self) -> bool {
        self.errors.clear();
        for key in self.changed_keys() {
            self.revalidate_key(key);
        }
        for d in ALL_SETTINGS {
            let before_err = validate_descriptor(d, &self.original, None);
            let raw = self.raw_inputs.get(d.key).map(String::as_str);
            if before_err.is_none()
                && let Some(err) = validate_descriptor(d, &self.working, raw)
            {
                self.errors.entry(d.key).or_insert(err);
            }
        }
        self.errors.is_empty()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ShortcutSpec {
    pub action: &'static str,
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

pub const SHORTCUT_SPECS: &[ShortcutSpec] = &[
    ShortcutSpec {
        action: "search",
        key: "hotkeys.search",
        label: "Search",
        description: "Open the search window.",
    },
    ShortcutSpec {
        action: "timeline",
        key: "hotkeys.timeline",
        label: "Open timeline",
        description: "Open the timeline in the main window.",
    },
    ShortcutSpec {
        action: "home",
        key: "hotkeys.home",
        label: "Open home",
        description: "Open the main window on Home.",
    },
    ShortcutSpec {
        action: "pause",
        key: "hotkeys.pause",
        label: "Pause and resume",
        description: "Pause capture, or resume it when paused.",
    },
    ShortcutSpec {
        action: "replay",
        key: "hotkeys.replay",
        label: "Save instant replay",
        description: "Save the instant replay buffer as a replay.",
    },
    ShortcutSpec {
        action: "lock",
        key: "hotkeys.lock",
        label: "Lock history",
        description: "Lock search and history until you unlock again.",
    },
    ShortcutSpec {
        action: "panic",
        key: "hotkeys.panic",
        label: "Panic flush",
        description: "Clear the replay buffer and queues from memory at once.",
    },
];

pub fn hotkey_from_keystroke(ks: &Keystroke) -> Option<String> {
    let ctrl = ks.modifiers.control;
    let alt = ks.modifiers.alt;
    let shift = ks.modifiers.shift;
    let win = ks.modifiers.platform;
    if !(ctrl || alt || win) {
        return None;
    }
    let key_name = canonical_gpui_key(&ks.key)?;
    let mut parts: Vec<&str> = Vec::with_capacity(5);
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift {
        parts.push("Shift");
    }
    if win {
        parts.push("Win");
    }
    let mut out = parts.join("+");
    out.push('+');
    out.push_str(&key_name);
    Some(out)
}

fn canonical_gpui_key(k: &str) -> Option<String> {
    if k.len() == 1 {
        let ch = k.chars().next()?;
        if ch.is_ascii_alphanumeric() {
            return Some(ch.to_ascii_uppercase().to_string());
        }
        if matches!(ch, ';' | '=' | ',' | '-' | '.' | '/' | '`' | '[' | '\\' | ']' | '\'') {
            return Some(ch.to_string());
        }
        return None;
    }
    let lower = k.to_ascii_lowercase();
    let named = match lower.as_str() {
        "space" => "Space",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        "end" => "End",
        "home" => "Home",
        "left" => "Left",
        "up" => "Up",
        "right" => "Right",
        "down" => "Down",
        "insert" => "Insert",
        "delete" => "Delete",
        "pause" => "Pause",
        "printscreen" => "PrintScreen",
        _ => {
            if let Some(rest) = lower.strip_prefix('f')
                && let Ok(num) = rest.parse::<u8>()
                && (1..=24).contains(&num)
            {
                return Some(format!("F{num}"));
            }
            return None;
        }
    };
    Some(named.to_string())
}

pub fn shortcut_used_by(s: &Settings, action: &str, combo: &str) -> Option<&'static ShortcutSpec> {
    if combo.is_empty() {
        return None;
    }
    SHORTCUT_SPECS.iter().find(|spec| {
        spec.action != action && s.hotkeys.get(spec.action).eq_ignore_ascii_case(combo)
    })
}

pub fn format_decimal_size(bytes: i64) -> String {
    let clamped = bytes.max(0) as f64;
    if clamped >= 1_000_000_000.0 {
        trf("{0} GB", &[&format!("{:.1}", clamped / 1_000_000_000.0)])
    } else if bytes > 0 && clamped < 100_000.0 {
        trf("{0} KB", &[&((bytes + 999) / 1000)])
    } else {
        trf("{0} MB", &[&format!("{:.1}", clamped / 1_000_000.0)])
    }
}

pub fn required_free_bytes(download_bytes: i64) -> i64 {
    let clamped = download_bytes.max(0);
    clamped + (clamped + 19) / 20
}

pub fn has_enough_space(download_bytes: i64, free_bytes: i64) -> bool {
    free_bytes >= required_free_bytes(download_bytes)
}

pub fn missing_space_bytes(download_bytes: i64, free_bytes: i64) -> i64 {
    (required_free_bytes(download_bytes) - free_bytes.max(0)).max(0)
}

pub fn short_revision(rev: &str) -> &str {
    if rev.len() > 7 { &rev[..7] } else { rev }
}

pub fn download_size_for(list: &ModelsList, target: &str) -> i64 {
    if target.eq_ignore_ascii_case("full") {
        list.full_bytes
    } else if target.eq_ignore_ascii_case("minimal") {
        list.minimal_bytes
    } else if target.eq_ignore_ascii_case("lite") {
        list.lite_bytes
    } else {
        list.components
            .iter()
            .find(|c| c.id.eq_ignore_ascii_case(target))
            .map(|c| c.bytes)
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amd_ep_note_shows_the_driver_state_while_the_toggle_is_on() {
        use br_contracts::AmdEpStatus;
        let st = |state: &str, detail: Option<&str>| AmdEpStatus::new(state, detail.map(str::to_string));
        let downloading = st(br_contracts::AMD_EP_DOWNLOADING, None);
        assert_eq!(None, amd_ep_note(Some(&downloading), false));
        assert_eq!(None, amd_ep_note(None, true));
        assert_eq!(AmdNoteLevel::Info, amd_ep_note(Some(&downloading), true).unwrap().0);
        assert_eq!(
            AmdNoteLevel::Ready,
            amd_ep_note(Some(&st(br_contracts::AMD_EP_READY, None)), true).unwrap().0
        );
        assert_eq!(
            AmdNoteLevel::Ready,
            amd_ep_note(Some(&st(br_contracts::AMD_EP_DOWNLOADED, None)), true).unwrap().0
        );
        let (level, text) =
            amd_ep_note(Some(&st(br_contracts::AMD_EP_FAILED, Some("0x80070005"))), true).unwrap();
        assert_eq!(AmdNoteLevel::Error, level);
        assert_eq!("AMD driver download failed: 0x80070005", text);
        assert_eq!(
            "AMD support needs Windows 11 24H2 or later.",
            amd_ep_note(Some(&st(br_contracts::AMD_EP_UNSUPPORTED, None)), true).unwrap().1
        );
        assert_eq!(
            AmdNoteLevel::Warning,
            amd_ep_note(Some(&st(br_contracts::AMD_EP_UNAVAILABLE, Some("dll missing"))), true).unwrap().0
        );
        assert_eq!(None, amd_ep_note(Some(&st("later", None)), true));
    }

    #[test]
    fn amd_toggle_is_off_by_default_and_shown_only_where_relevant() {
        let d = find_descriptor(AMD_EXPERIMENTAL_KEY).unwrap();
        assert_eq!("inference", d.group);
        assert_eq!(SettingKind::Bool, d.kind);
        assert_eq!("AMD NPU and GPU (Experimental)", d.label);
        let mut s = Settings::default();
        assert!(!get_bool(&s, AMD_EXPERIMENTAL_KEY));
        set_bool(&mut s, AMD_EXPERIMENTAL_KEY, true);
        assert!(s.inference.amd_experimental);
        let gpu = |vendor: &str| GpuInfo {
            name: "Adapter".to_string(),
            vendor: vendor.to_string(),
            integrated: true,
            vram_mb: 512,
            luid: String::new(),
            driver: String::new(),
            codecs: Vec::new(),
        };
        assert!(has_amd_gpu(&[gpu("Intel"), gpu("AMD")]));
        assert!(!has_amd_gpu(&[gpu("Intel"), gpu("NVIDIA")]));
        assert!(amd_setting_shown(Some(true), false));
        assert!(amd_setting_shown(None, false));
        assert!(!amd_setting_shown(Some(false), false));
        assert!(amd_setting_shown(Some(false), true));
    }

    #[test]
    fn laptop_mode_is_a_choice_card_in_inference() {
        let d = find_descriptor("inference.laptopMode").unwrap();
        assert_eq!("inference", d.group);
        assert_eq!(SettingKind::Choice, d.kind);
        let values: Vec<&str> = d.choices.iter().map(|c| c.value).collect();
        assert_eq!(br_contracts::LAPTOP_MODES.to_vec(), values);
        let mut s = Settings::default();
        assert_eq!("npuElseCpu", get_string(&s, "inference.laptopMode"));
        set_string(&mut s, "inference.laptopMode", "igpuOnAcOnly".to_string());
        assert_eq!("igpuOnAcOnly", s.inference.laptop_mode);
        assert!(validate_descriptor(d, &s, None).is_none());
    }

    #[test]
    fn image_tokens_choices_include_automatic_first() {
        let d = find_descriptor("inference.imageTokens").unwrap();
        assert_eq!("inference", d.group);
        assert_eq!(SettingKind::IntChoice, d.kind);
        assert_eq!(("0", "Automatic"), (d.choices[0].value, d.choices[0].label));
        let values: Vec<&str> = d.choices.iter().map(|c| c.value).collect();
        assert_eq!(vec!["0", "70", "140", "280"], values);
        let mut s = Settings::default();
        assert_eq!(0, get_int(&s, "inference.imageTokens"));
        assert!(validate_descriptor(d, &s, None).is_none());
        for valid in [70, 140, 280, 0] {
            set_int(&mut s, "inference.imageTokens", valid);
            assert!(validate_descriptor(d, &s, None).is_none(), "valid={valid}");
        }
        set_int(&mut s, "inference.imageTokens", 35);
        assert!(validate_descriptor(d, &s, None).is_some());
    }

    #[test]
    fn mode_key_set_back_to_its_stored_value_is_pinned_custom() {
        let mut s = Settings::default();
        s.performance.mode = "high".to_string();
        let stored = s.capture.interval_ms;
        let mut ed = SettingsEditor::new(s);
        ed.set_raw_text("capture.intervalMs", stored.to_string());
        assert!(ed.is_key_changed("capture.intervalMs"));
        assert!(ed.working.performance.custom.iter().any(|k| k == "capture.intervalMs"));
        assert_eq!(stored, ed.working.capture.interval_ms);
        ed.set_bool("governance.ecoQos", ed.original.governance.eco_qos);
        assert!(ed.working.performance.custom.iter().any(|k| k == "governance.ecoQos"));
        ed.set_bool("ui.trayIcon", true);
        assert!(!ed.working.performance.custom.iter().any(|k| k == "ui.trayIcon"));
        ed.discard();
        assert!(ed.changed_keys().is_empty());
        assert!(ed.working.performance.custom.is_empty());
    }

    #[test]
    fn cpu_threads_is_an_auto_plus_numbers_card_in_inference() {
        let d = find_descriptor("inference.cpuThreads").unwrap();
        assert_eq!("inference", d.group);
        assert_eq!(SettingKind::IntChoice, d.kind);
        assert_eq!(("0", "Auto (recommended)"), (d.choices[0].value, d.choices[0].label));
        let nums: Vec<i32> = d.choices[1..].iter().map(|c| c.value.parse().unwrap()).collect();
        assert_eq!((1..=br_contracts::CPU_THREADS_MAX).collect::<Vec<_>>(), nums);
        let mut s = Settings::default();
        assert_eq!(0, get_int(&s, "inference.cpuThreads"));
        assert!(validate_descriptor(d, &s, None).is_none());
        set_int(&mut s, "inference.cpuThreads", 6);
        assert_eq!(6, s.inference.cpu_threads);
        assert!(validate_descriptor(d, &s, None).is_none());
        set_int(&mut s, "inference.cpuThreads", 65);
        assert!(validate_descriptor(d, &s, None).is_some());
    }

    #[test]
    fn every_schema_group_has_descriptors() {
        for s in SUB_CATEGORIES.iter().filter(|s| s.target == SubTarget::Schema) {
            assert!(
                descriptors_in_group(s.id).next().is_some(),
                "group {} should have descriptors",
                s.id
            );
        }
    }

    #[test]
    fn every_sub_category_in_exactly_one_category() {
        let flat: Vec<&str> = SETTINGS_CATEGORIES.iter().flat_map(|c| c.subs.iter().copied()).collect();
        let groups: Vec<&str> = SETTINGS_NAV_GROUPS.iter().map(|g| g.id).collect();
        assert_eq!(groups, flat);
        let subs: Vec<&str> = SUB_CATEGORIES.iter().map(|s| s.id).collect();
        assert_eq!(groups, subs);
        for (g, page) in PAGE_GROUPS {
            assert_eq!(sub_category(g).map(|s| s.target), Some(SubTarget::ShellPage(page)), "{g}");
        }
        for s in SUB_CATEGORIES {
            assert!(!s.description.is_empty() && !s.description.ends_with('.'), "{}", s.id);
            for (param, _) in s.related {
                assert_ne!(resolve_route(Some(param)), resolve_route(None), "{}: {param}", s.id);
            }
        }
        assert_eq!(5, SETTINGS_CATEGORIES.len());
    }

    #[test]
    fn category_ids_clash_with_no_group_id_or_key() {
        for c in SETTINGS_CATEGORIES {
            assert!(SETTINGS_NAV_GROUPS.iter().all(|g| !g.id.eq_ignore_ascii_case(c.id)), "{}", c.id);
            assert!(!c.id.contains('.'), "{}", c.id);
            assert!(renamed_group(c.id).is_none(), "{}", c.id);
        }
    }

    fn flat_keys(v: &serde_json::Value, prefix: &str, out: &mut Vec<String>) {
        match v {
            serde_json::Value::Object(map) if !map.is_empty() && prefix != "mcp.tools" => {
                for (k, child) in map {
                    let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                    flat_keys(child, &key, out);
                }
            }
            _ => out.push(prefix.to_string()),
        }
    }

    #[test]
    fn every_settings_key_is_placed_or_hidden() {
        let v = serde_json::to_value(br_contracts::Settings::default()).unwrap();
        let mut keys = Vec::new();
        flat_keys(&v, "", &mut keys);
        assert!(keys.len() > 100, "{}", keys.len());
        for k in &keys {
            assert!(
                sub_of_key(k).is_some() || HIDDEN_KEYS.contains(&k.as_str()),
                "{k} has no place in Settings"
            );
        }
        for d in ALL_SETTINGS {
            assert!(!HIDDEN_KEYS.contains(&d.key), "{}", d.key);
        }
    }

    #[test]
    fn ui_settings_carry_every_contract_key() {
        let mut contract = Vec::new();
        flat_keys(&serde_json::to_value(br_contracts::Settings::default()).unwrap(), "", &mut contract);
        let mut ui = Vec::new();
        flat_keys(&serde_json::to_value(Settings::default()).unwrap(), "", &mut ui);
        let missing: Vec<_> = contract.iter().filter(|k| !ui.contains(k)).collect();
        let extra: Vec<_> = ui.iter().filter(|k| !contract.contains(k)).collect();
        assert!(missing.is_empty() && extra.is_empty(), "missing {missing:?}, extra {extra:?}");
    }

    #[test]
    fn nsfw_rows_follow_the_level() {
        assert!(find_descriptor("privacy.nsfwGrid").is_none());
        assert!(find_descriptor("privacy.nsfwDetector").is_none());
        let mut s = Settings::default();
        let precision = find_descriptor("privacy.nsfwPrecision").unwrap();
        let threshold = find_descriptor("privacy.nsfwThreshold").unwrap();
        assert!(precision.is_enabled(&s) && threshold.is_enabled(&s));
        set_string(&mut s, "privacy.nsfwLevel", "fast".to_string());
        assert!(!precision.is_enabled(&s) && threshold.is_enabled(&s));
        set_string(&mut s, "privacy.nsfwLevel", "balanced".to_string());
        assert!(precision.is_enabled(&s) && !threshold.is_enabled(&s));
        s.privacy.nsfw_filter = false;
        assert!(!precision.is_enabled(&s));
        for key in ["privacy.nsfwLevel", "privacy.nsfwPrecision", "inference.embeddingModel"] {
            let d = find_descriptor(key).unwrap();
            for c in d.choices {
                let mut t = Settings::default();
                set_string(&mut t, key, c.value.to_string());
                assert_eq!(c.value, get_string(&t, key));
            }
        }
    }

    #[test]
    fn runtime_row_writes_runtime_and_device() {
        let mut s = Settings::default();
        assert_eq!("auto", get_string(&s, "inference.runtime"));
        set_string(&mut s, "inference.runtime", "ort:cpu".to_string());
        assert_eq!(("ort", "cpu"), (s.inference.runtime.as_str(), s.inference.device.as_str()));
        assert_eq!("ort:cpu", get_string(&s, "inference.runtime"));
        set_string(&mut s, "inference.runtime", "auto".to_string());
        assert_eq!(("auto", "auto"), (s.inference.runtime.as_str(), s.inference.device.as_str()));
        set_string(&mut s, "inference.runtime", "ort:cpu".to_string());
        set_string(&mut s, "inference.device", "npu".to_string());
        assert_eq!(("auto", "npu"), (s.inference.runtime.as_str(), s.inference.device.as_str()));
        set_string(&mut s, "inference.runtime", "openvino:gpu".to_string());
        set_string(&mut s, "inference.device", "cpu".to_string());
        assert_eq!(("openvino", "cpu"), (s.inference.runtime.as_str(), s.inference.device.as_str()));
        assert_eq!(Some("index"), sub_of_key("inference.embeddingModel"));
        let lite = Settings { inference: crate::mock::InferenceSettings { edition: "lite".into(), ..Default::default() }, ..Default::default() };
        assert!(!find_descriptor("inference.embeddingModel").unwrap().is_enabled(&lite));
    }

    #[test]
    fn whisper_row_only_in_full() {
        let d = find_descriptor("audio.whisperModel").unwrap();
        assert_eq!("audio", d.group);
        let values: Vec<_> = d.choices.iter().map(|c| c.value).collect();
        assert_eq!(br_contracts::settings::WHISPER_MODELS.to_vec(), values);
        let mut s = Settings::default();
        assert!(d.is_enabled(&s));
        s.inference.edition = "lite".to_string();
        assert!(!d.is_enabled(&s));
    }

    #[test]
    fn every_descriptor_group_is_a_schema_sub() {
        for d in ALL_SETTINGS {
            assert_eq!(
                sub_category(d.group).map(|s| s.target),
                Some(SubTarget::Schema),
                "{} in {}",
                d.key,
                d.group
            );
        }
        for (_, sub) in PAGE_KEYS {
            assert!(sub_category(sub).is_some(), "{sub}");
        }
    }

    #[test]
    fn resolve_route_maps_category_sub_alias_and_key() {
        let first = SettingsRoute::Category("appearanceBehavior");
        assert_eq!(first, resolve_route(None));
        assert_eq!(first, resolve_route(Some("nope")));
        assert_eq!(first, resolve_route(Some("no.such.key")));
        assert_eq!(SettingsRoute::Category("captureSearch"), resolve_route(Some("capturesearch")));
        assert_eq!(SettingsRoute::Sub("storage"), resolve_route(Some("storage")));
        assert_eq!(SettingsRoute::Sub("storage"), resolve_route(Some("Retention")));
        assert_eq!(SettingsRoute::Sub("about"), resolve_route(Some("update")));
        assert_eq!(SettingsRoute::Sub("osIntegrity"), resolve_route(Some("osintegrity")));
        assert_eq!(SettingsRoute::Sub("capture"), resolve_route(Some("capture")));
        assert_eq!(
            SettingsRoute::Setting { sub: "nsfw", key: "privacy.nsfwFilter" },
            resolve_route(Some("privacy.nsfwfilter"))
        );
        assert_eq!(
            SettingsRoute::Setting { sub: "shortcuts", key: "hotkeys.panic" },
            resolve_route(Some("hotkeys.panic"))
        );
        assert_eq!(
            SettingsRoute::Setting { sub: "mcpTools", key: "mcp.fullImages" },
            resolve_route(Some("mcp.fullimages"))
        );
        assert_eq!(
            SettingsRoute::Setting { sub: "models", key: "inference.edition" },
            resolve_route(Some("inference.edition"))
        );
    }

    #[test]
    fn keys_to_sync_skips_pending_and_focused() {
        let all = ["ai.model", "ai.endpoint", "ipc.pipeName", "audio.language"];
        assert_eq!(
            vec!["ipc.pipeName"],
            keys_to_sync(&all, &["ai.endpoint", "audio.language"], Some("ai.model"))
        );
        assert_eq!(
            vec!["ai.model", "ipc.pipeName", "audio.language"],
            keys_to_sync(&all, &["ai.endpoint"], Some("ai.endpoint"))
        );
    }

    #[test]
    fn keys_to_sync_all_when_none_focused() {
        let all = ["ai.model", "ai.endpoint"];
        assert_eq!(all.to_vec(), keys_to_sync(&all, &[], None));
        assert!(keys_to_sync(&[], &["ai.model"], Some("ai.model")).is_empty());
    }

    #[test]
    fn mock_page_routes_reach_every_settings_page() {

        use crate::args::Page;
        assert_eq!(Some((Page::Settings, None)), parse_page_route("settings"));
        assert_eq!(Some((Page::Home, None)), parse_page_route("home"));
        assert_eq!(Some((Page::Mcp, None)), parse_page_route("MCP"));
        assert_eq!(
            Some((Page::Settings, Some("privacySecurity".to_string()))),
            parse_page_route("settings/privacy-security")
        );
        assert_eq!(
            Some((Page::Settings, Some("osIntegrity".to_string()))),
            parse_page_route("settings/privacy-security/os-integrity")
        );
        assert_eq!(
            Some((Page::Settings, Some("privacy.nsfwFilter".to_string()))),
            parse_page_route("settings/privacy-security/nsfw/privacy.nsfwFilter")
        );
        assert_eq!(Some((Page::Bench, None)), parse_page_route("settings/diagnostic-feedback/bench"));
        assert_eq!(Some((Page::Mcp, None)), parse_page_route("settings/privacy-security/mcp-tools"));
        assert_eq!(None, parse_page_route("settings/privacy-security/replay"));
        assert_eq!(None, parse_page_route("settings/nope"));
        assert_eq!(None, parse_page_route("settings/privacy-security/nsfw/capture.enabled"));
        assert_eq!(None, parse_page_route("home/extra"));
        for c in SETTINGS_CATEGORIES {
            assert!(parse_page_route(&format!("settings/{}", c.id)).is_some(), "{}", c.id);
            for s in c.subs {
                assert!(parse_page_route(&format!("settings/{}/{s}", c.id)).is_some(), "{s}");
            }
        }
    }

    #[test]
    fn crumbs_root_first() {
        let r = SettingsRoute::Setting { sub: "redaction", key: "privacy.redactCards" };
        let crumbs = r.crumbs();
        assert_eq!(2, crumbs.len());
        assert_eq!(SettingsRoute::Category("privacySecurity"), crumbs[0].0);
        assert_eq!("Privacy & Security", crumbs[0].1);
        assert_eq!(SettingsRoute::Sub("redaction"), crumbs[1].0);
        assert_eq!("Redaction", crumbs[1].1);
        assert_eq!(1, SettingsRoute::Category("diagnosticFeedback").crumbs().len());
        assert_eq!(SettingsRoute::Sub("redaction"), r.page());
        assert_eq!(
            "Settings > Capture & Search > Screen capture",
            settings_path(SettingsRoute::Sub("capture"))
        );
    }

    #[test]
    fn category_page_lists_every_sub_in_order() {
        for c in SETTINGS_CATEGORIES {
            let ids: Vec<&str> = subs_for(c.id).iter().map(|s| s.id).collect();
            assert_eq!(c.subs.to_vec(), ids, "{}", c.id);
        }
        assert!(subs_for("nope").is_empty());
        assert_eq!(Some("diagnosticFeedback"), category_of_sub("bench").map(|c| c.id));
        assert_eq!(Some("diagnosticFeedback"), category_of_sub("log").map(|c| c.id));
        assert_eq!(Some("privacySecurity"), category_of_sub("audit").map(|c| c.id));
    }

    #[test]
    fn search_label_prefix_beats_description() {
        let hits = search_settings("redact", SEARCH_MAX);
        assert!(!hits.is_empty());
        assert!(hits.windows(2).all(|w| w[0].score >= w[1].score));
        let top = &hits[0];
        assert_eq!(3, top.score, "{top:?}");
        let hits = search_settings("Monitors", SEARCH_MAX);
        assert_eq!(
            SettingsRoute::Setting { sub: "capture", key: "capture.monitors" },
            hits[0].route
        );
    }

    #[test]
    fn search_finds_the_translated_label() {
        let de = crate::i18n::parse_catalog(include_str!("../../locales/de.json")).unwrap();
        let de_tr = |en: &'static str| -> &'static str { de.get(en).copied().unwrap_or(en) };
        let de_label = de_tr("Instant replay");
        assert_ne!("Instant replay", de_label, "de catalog has no translation");
        let hits = search_settings_in(de_label, SEARCH_MAX, &de_tr);
        assert!(hits.iter().any(|h| h.route == SettingsRoute::Sub("replay")), "{hits:?}");
        let hit = hits.iter().find(|h| h.route == SettingsRoute::Sub("replay")).unwrap();
        assert_eq!(de_label, hit.label);
    }

    #[test]
    fn search_finds_page_keywords() {
        let hits = search_settings("whisper", SEARCH_MAX);
        assert!(
            hits.iter().any(|h| matches!(h.route.sub(), Some("models" | "audio"))),
            "{hits:?}"
        );
        let hits = search_settings("changelog", SEARCH_MAX);
        assert!(hits.iter().any(|h| h.route == SettingsRoute::Sub("about")), "{hits:?}");
    }

    #[test]
    fn search_caps_at_eight() {
        assert!(search_settings("e", SEARCH_MAX).len() <= 8);
        assert_eq!(8, search_settings("e", SEARCH_MAX).len());
    }

    #[test]
    fn search_empty_query_returns_nothing() {
        assert!(search_settings("", SEARCH_MAX).is_empty());
        assert!(search_settings("   ", SEARCH_MAX).is_empty());
        assert!(search_settings("zzzzqqq", SEARCH_MAX).is_empty());
    }

    #[test]
    fn every_category_and_sub_label_translated() {
        let same_word = ["Audio", "Benchmark", "Keyframes"];
        let catalogs = [
            ("ja", include_str!("../../locales/ja.json")),
            ("ko", include_str!("../../locales/ko.json")),
            ("de", include_str!("../../locales/de.json")),
            ("zh-CN", include_str!("../../locales/zh-CN.json")),
            ("es", include_str!("../../locales/es.json")),
            ("fr", include_str!("../../locales/fr.json")),
            ("pt-BR", include_str!("../../locales/pt-BR.json")),
            ("vi", include_str!("../../locales/vi.json")),
            ("ru", include_str!("../../locales/ru.json")),
        ];
        let labels = SETTINGS_CATEGORIES
            .iter()
            .map(|c| c.label)
            .chain(SETTINGS_NAV_GROUPS.iter().map(|g| g.label))
            .chain(SUB_CATEGORIES.iter().map(|s| s.description));
        let labels: Vec<&str> = labels.collect();
        for (code, json) in catalogs {
            let c = crate::i18n::parse_catalog(json).unwrap();
            for &l in &labels {
                let t = c.get(l).copied().unwrap_or(l);
                assert!(t != l || same_word.contains(&l), "{code}: {l:?} is not translated");
            }
        }
    }

    #[test]
    fn ui_strings_name_real_settings_paths() {
        let keys: Vec<String> = serde_json::from_str(include_str!("../../locales/keys.json")).unwrap();
        let windows_pages = ["System", "Personalization", "Accessibility", "Privacy & security", "Apps"];
        for k in &keys {
            let mut rest = k.as_str();
            while let Some(pos) = rest.find("Settings > ") {
                let windows = rest[..pos].ends_with("Windows ");
                rest = &rest[pos + "Settings > ".len()..];
                let mut parts = rest.split(" > ");
                let a_raw = parts.next().unwrap_or("");
                let b = parts.next().unwrap_or("");
                let a = if b.is_empty() {
                    a_raw.trim_end_matches(['.', ',', ';', ':', ')'])
                } else {
                    a_raw
                };
                if windows || windows_pages.iter().any(|w| a.starts_with(w)) {
                    continue;
                }
                let cat = SETTINGS_CATEGORIES
                    .iter()
                    .find(|c| a == c.label)
                    .unwrap_or_else(|| panic!("{k:?}: {a:?} is not a Settings category"));
                assert!(
                    b.is_empty()
                        || cat.subs.iter().any(|s| b.starts_with(SETTINGS_NAV_GROUPS
                        .iter()
                        .find(|g| g.id == *s)
                        .map(|g| g.label)
                        .unwrap_or("\u{0}"))),
                    "{k:?}: {b:?} is not a page of {a:?}"
                );
            }
        }
    }

    #[test]
    fn not_equal_gate_greys_when_the_value_matches() {
        let d = SettingDescriptor { enabled_when: Some(("log.level", "!debug")), ..ALL_SETTINGS[0] };
        let mut s = Settings::default();
        s.log.level = "info".to_string();
        assert!(d.is_enabled(&s));
        s.log.level = "debug".to_string();
        assert!(!d.is_enabled(&s));
    }

    #[test]
    fn settings_editor_tracks_diffs_and_validation() {
        let mut ed = SettingsEditor::new(Settings::default());
        assert!(ed.changed_keys().is_empty());

        ed.set_raw_text("capture.intervalMs", "100".to_string());
        assert!(!ed.validate_all_changed());
        assert!(ed.errors.contains_key("capture.intervalMs"));

        ed.set_raw_text("capture.intervalMs", "1500".to_string());
        assert!(ed.validate_all_changed());
        assert_eq!(ed.changed_keys(), vec!["capture.intervalMs"]);

        ed.set_raw_text("ipc.maxResults", "5".to_string());
        assert!(!ed.validate_all_changed());
        assert!(ed.errors.contains_key("ipc.defaultResults"));

        ed.discard();
        assert!(ed.changed_keys().is_empty());
        assert!(ed.errors.is_empty());
    }

    #[test]
    fn gated_settings_chain_matches_winui() {
        let mut s = Settings::default();
        let allow_purge = find_descriptor("ipc.allowPurge").unwrap();
        assert!(!allow_purge.is_enabled(&s));
        s.ipc.allow_control = true;
        assert!(!allow_purge.is_enabled(&s));
        s.ipc.enabled = true;
        assert!(allow_purge.is_enabled(&s));
    }

    #[test]
    fn models_decimal_size_and_headroom_match_winui() {
        assert_eq!(format_decimal_size(515_000_000), "515.0 MB");
        assert_eq!(format_decimal_size(1_500_000_000), "1.5 GB");
        assert_eq!(format_decimal_size(2_345), "3 KB");
        assert_eq!(format_decimal_size(1), "1 KB");
        assert_eq!(format_decimal_size(99_999), "100 KB");
        assert_eq!(format_decimal_size(100_000), "0.1 MB");
        assert!(has_enough_space(100_000_000, 105_000_000));
        assert!(!has_enough_space(100_000_000, 104_000_000));
        assert_eq!(missing_space_bytes(100_000_000, 104_000_000), 1_000_000);
        assert_eq!(short_revision("abcdef123456"), "abcdef1");
    }

    #[test]
    fn no_setting_other_than_ocr_engine_mentions_paddle_ocr() {
        for d in ALL_SETTINGS {
            assert!(!d.label.contains("PaddleOCR"), "{} label", d.key);
            if let Some(desc) = d.description {
                if d.key == "ocr.engine" {
                    assert!(desc.contains("PaddleOCR"), "ocr.engine description should mention PaddleOCR");
                } else {
                    assert!(!desc.contains("PaddleOCR"), "{} description", d.key);
                }
            }
            if let Some(warn) = d.warning {
                assert!(!warn.contains("PaddleOCR"), "{} warning", d.key);
            }
            for c in d.choices {
                assert!(!c.label.contains("PaddleOCR"), "{} choice {}", d.key, c.value);
            }
        }
    }

    #[test]
    fn settings_schema_has_no_fake_inference_row() {
        assert!(find_descriptor("inference.fake").is_none());
        assert!(
            ALL_SETTINGS
                .iter()
                .all(|d| d.key != "inference.fake" && !d.label.contains("Fake inference"))
        );
    }

    #[test]
    fn performance_group_first_in_section() {
        let cat = category("inferencePerformance").expect("inferencePerformance category");
        assert_eq!(Some(&"performance"), cat.subs.first());
        let first_nav = SETTINGS_NAV_GROUPS
            .iter()
            .position(|g| g.id == "performance")
            .unwrap();
        let inf_nav = SETTINGS_NAV_GROUPS
            .iter()
            .position(|g| g.id == "inference")
            .unwrap();
        assert!(first_nav < inf_nav);
        assert_eq!(SubTarget::View, sub_category("performance").unwrap().target);
        assert_eq!(Some("performance"), sub_of_key("performance.mode"));
        assert_eq!(Some("performance"), sub_of_key("performance.batteryMode"));
        assert_eq!(Some("performance"), sub_of_key("performance.custom"));
    }
}
