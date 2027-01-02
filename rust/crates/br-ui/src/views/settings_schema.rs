// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Complete 1:1 port of WinUI `SettingsSchema.cs`, `SettingsEditor.cs`, `SettingsDiff.cs`,
//! `HotkeyFormat.cs`, `ShortcutRules.cs`, and `ModelsFormat` (`ModelsLogic.cs`) with verbatim
//! labels, descriptions, choices, warnings, gating rules, and validation from `Resources.resw`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use br_contracts::Hotkey;
use gpui::Keystroke;

use crate::fluent::icons::{
    CLOUD, CODE_PROMPT, COLOR_PALETTE, DIAGNOSTIC, DOCUMENT, DOWNLOAD, FEEDBACK, FILTER, FONT_SIZE,
    HELP, HIDE, INFO, KEYBOARD, LINK, LOCK, MONITOR, RINGER, ROBOT, SAVE_AS, SHIELD,
    SPEED_HIGH, STORAGE, VIDEO, VOLUME,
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
    SettingsNavGroup { id: "notifications", label: "Notifications", glyph: RINGER },
    SettingsNavGroup { id: "privacy", label: "Privacy", glyph: SHIELD },
    SettingsNavGroup { id: "redaction", label: "Redaction", glyph: HIDE },
    SettingsNavGroup { id: "nsfw", label: "Explicit images", glyph: FILTER },
    SettingsNavGroup { id: "security", label: "Security", glyph: LOCK },
    SettingsNavGroup { id: "osIntegrity", label: "OS Integrity", glyph: SHIELD },
    SettingsNavGroup { id: "ipc", label: "IPC and MCP", glyph: LINK },
    SettingsNavGroup { id: "mcpTools", label: "MCP tools and approvals", glyph: ROBOT },
    SettingsNavGroup { id: "gate", label: "Recall Gate", glyph: CODE_PROMPT },
    SettingsNavGroup { id: "integrations", label: "Integrations", glyph: LINK },
    SettingsNavGroup { id: "audit", label: "Audit log", glyph: DIAGNOSTIC },
    SettingsNavGroup { id: "capture", label: "Screen capture", glyph: MONITOR },
    SettingsNavGroup { id: "replay", label: "Instant replay", glyph: VIDEO },
    SettingsNavGroup { id: "audio", label: "Audio", glyph: VOLUME },
    SettingsNavGroup { id: "storage", label: "Storage and retention", glyph: STORAGE },
    SettingsNavGroup { id: "backup", label: "Backup", glyph: SAVE_AS },
    SettingsNavGroup { id: "ocr", label: "Text recognition and search", glyph: FONT_SIZE },
    SettingsNavGroup { id: "performance", label: "Performance and hardware", glyph: SPEED_HIGH },
    SettingsNavGroup { id: "models", label: "Models", glyph: DOWNLOAD },
    SettingsNavGroup { id: "ai", label: "AI Features", glyph: CLOUD },
    SettingsNavGroup { id: "log", label: "Logs and diagnostics", glyph: DOCUMENT },
    SettingsNavGroup { id: "feedback", label: "Diagnostics & feedback", glyph: FEEDBACK },
    SettingsNavGroup { id: "help", label: "User guide", glyph: HELP },
    SettingsNavGroup { id: "about", label: "About", glyph: INFO },
];

#[derive(Debug, Clone, Copy)]
pub struct SettingsCategory {
    pub id: &'static str,
    pub label: &'static str,
    pub glyph: &'static str,
    pub subs: &'static [&'static str],
}

const APPEARANCE: SettingsCategory = SettingsCategory {
    id: "appearanceBehavior",
    label: "Appearance & Behavior",
    glyph: COLOR_PALETTE,
    subs: &["appearance", "shortcuts", "notifications"],
};
const PRIVACY: SettingsCategory = SettingsCategory {
    id: "privacySecurity",
    label: "Privacy & Security",
    glyph: SHIELD,
    subs: &["privacy", "redaction", "nsfw", "security", "osIntegrity", "ipc", "mcpTools", "gate", "integrations", "audit"],
};
const CAPTURE: SettingsCategory = SettingsCategory {
    id: "captureSearch",
    label: "Capture & Search",
    glyph: MONITOR,
    subs: &["capture", "replay", "audio", "storage", "backup", "ocr"],
};
const INFERENCE: SettingsCategory = SettingsCategory {
    id: "inferencePerformance",
    label: "Inference & Performance",
    glyph: SPEED_HIGH,
    subs: &["performance", "models", "ai"],
};
const USER_GUIDE: SettingsCategory = SettingsCategory { id: "userGuide", label: "User guide", glyph: HELP, subs: &["help"] };
const ABOUT: SettingsCategory = SettingsCategory { id: "about", label: "About", glyph: INFO, subs: &["about"] };

pub const SETTINGS_CATEGORIES: &[SettingsCategory] = &[APPEARANCE, PRIVACY, CAPTURE, INFERENCE, USER_GUIDE, ABOUT];

const OLD_CATEGORY: (&str, &[&str]) = ("diagnosticFeedback", &["bench", "log", "help", "about"]);
const OLD_INFERENCE_PAGES: (&str, &[&str]) = ("inferencePerformance", &["inference", "governance", "bench"]);

impl SettingsCategory {
    pub fn only_page(&self) -> Option<&'static str> {
        match self.subs {
            [page] => Some(page),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubTarget {
    Schema,
    View,
    ShellPage(crate::args::Page),
    MainPage(crate::args::Page),
    Guide(&'static str),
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
    sub("notifications", "A switch for each notification, quiet in full screen", SubTarget::Schema),
    SubCategory {
        related: &[("danger", "Delete and export")],
        ..sub("privacy", "Excluded apps and windows, search history", SubTarget::Schema)
    },
    sub("redaction", "Passwords, card numbers and other text blacked out", SubTarget::Schema),
    SubCategory {
        related: &[("privacy.nsfwDevice", "Device and precision of the filter")],
        ..sub("nsfw", "Filter strength", SubTarget::Schema)
    },
    sub("security", "Unlock, relock times, key protection", SubTarget::Schema),
    sub("backup", "Back up and restore the history", SubTarget::View),
    sub("osIntegrity", "Check Windows startup locations for changes", SubTarget::View),
    SubCategory {
        related: &[("mcpClients", "AI assistants (MCP)"), ("mcpTools", "MCP tools and approvals")],
        ..sub("ipc", "Local scripts and AI assistants", SubTarget::Schema)
    },
    sub(
        "mcpTools",
        "Tools and approvals for AI assistants",
        SubTarget::View,
    ),
    sub("mcpClients", "Let AI tools such as Claude and Cursor search your history.", SubTarget::MainPage(crate::args::Page::Mcp)),
    SubCategory {
        related: &[("gateRules", "Recall Gate rules"), ("integrations", "Integrations"), ("ipc", "IPC and MCP")],
        ..sub("gate", "Options for Recall Gate rules", SubTarget::Schema)
    },
    sub("danger", "Delete captures, replays or everything", SubTarget::MainPage(crate::args::Page::Danger)),
    sub("gateRules", "Rules, editor, import and export", SubTarget::MainPage(crate::args::Page::Gate)),
    SubCategory {
        related: &[("gate", "Recall Gate")],
        ..sub("integrations", "HTTP, webhooks and Home Assistant from Recall Gate rules", SubTarget::Schema)
    },
    sub(
        "audit",
        "What left this PC and what assistants did",
        SubTarget::ShellPage(crate::args::Page::Audit),
    ),
    sub("capture", "When screens are saved, monitors, pictures", SubTarget::Schema),
    SubCategory {
        related: &[("replay.encoder", "Replay encoder")],
        ..sub("replay", "Length, frame rate, exports", SubTarget::Schema)
    },
    SubCategory {
        related: &[("audio.whisperModel", "Speech model")],
        ..sub("audio", "System audio, microphone", SubTarget::Schema)
    },
    SubCategory {
        related: &[("danger", "Delete and export")],
        ..sub("storage", "Disk space limits and how long history is kept", SubTarget::Schema)
    },
    SubCategory {
        related: &[("ocr.engine", "Text recognition engine and model"), ("ocr.device", "Text recognition device and precision"), ("inference.embeddingModel", "Search model")],
        ..sub("ocr", "Languages, update older captures", SubTarget::Schema)
    },
    sub("performance", "Preset, quality, hardware and limits", SubTarget::View),
    sub("models", "Which models are used, download and remove, Full or Lite", SubTarget::View),
    sub("ai", "AI provider, AI Ask and image descriptions", SubTarget::Schema),
    sub("log", "Log detail and the diagnostics report", SubTarget::Guide("feedback#logs-and-diagnostics")),
    sub("feedback", "Report a problem, send an idea", SubTarget::Guide("feedback")),
    sub("help", "What each page and setting does", SubTarget::ShellPage(crate::args::Page::Help)),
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
    let sub = if guide_place(sub).is_some() { "help" } else { sub };
    SETTINGS_CATEGORIES.iter().find(|c| c.subs.contains(&sub))
}

pub fn guide_place(sub: &str) -> Option<&'static str> {
    match sub_category(sub)?.target {
        SubTarget::Guide(place) => Some(place),
        _ => None,
    }
}

pub fn related_parent(sub: &str) -> Option<(&'static SubCategory, &'static str)> {
    SUB_CATEGORIES.iter().find_map(|p| {
        p.related
            .iter()
            .find(|(id, _)| *id == sub)
            .filter(|_| category_of_sub(p.id).is_some())
            .map(|(_, label)| (p, *label))
    })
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

pub fn perf_mode_line(mode: br_contracts::performance::PerfMode) -> &'static str {
    use br_contracts::performance::PerfMode;
    match mode {
        PerfMode::Throttled => tr("As little as possible"),
        PerfMode::Low => tr("Quiet and light"),
        PerfMode::Normal => tr("Right for most PCs"),
        PerfMode::High => tr("Catches up faster"),
        PerfMode::Highest => tr("For strong PCs"),
        PerfMode::FullSteam => tr("Nearly everything. Hot and loud"),
    }
}

pub const QUALITY_KEYS: [&str; 5] =
    ["capture.intervalMs", "capture.maxWidth", "keyframes.quality", "replay.fps", "replay.scalePercent"];

pub const LIMIT_ROWS: [&str; 6] = [
    "governance.deferCpuPercent",
    "governance.deferGpuPercent",
    "governance.gpuYield",
    "governance.ecoQos",
    "governance.pauseOnBattery",
    "inference.laptopMode",
];

pub const ADVANCED_ROWS: [&str; 16] = [
    "inference.device",
    "inference.gpuAdapter",
    "inference.embeddingPrecision",
    "ocr.device",
    "ocr.precision",
    "inference.nerPrecision",
    "privacy.nsfwDevice",
    "privacy.nsfwGpuAdapter",
    "privacy.nsfwPrecision",
    "inference.amdMode",
    "inference.amdPackages",
    "inference.imageTokens",
    "inference.cpuThreads",
    "inference.idleExitS",
    "replay.encoder",
    "replay.encoderAdapter",
];

pub fn advanced_rows(group: &str) -> &'static [&'static str] {
    match group {
        "performance" => &ADVANCED_ROWS,
        "capture" => &[
            "capture.maxWidth",
            "keyframes.format",
            "keyframes.quality",
            "capture.dhashThreshold",
            "capture.dirtyMinPercent",
            "capture.ignoreWallpaper",
        ],
        "replay" => &[
            "replay.layout",
            "replay.resolution",
            "replay.scalePercent",
            "replay.fps",
            "replay.bitrateKbps",
            "replay.sampleSeconds",
        ],
        "ocr" => &["index.dim", "index.weakMatchBelow"],
        "ipc" => &[
            "ipc.pipeName",
            "ipc.defaultResults",
            "ipc.maxResults",
            "ipc.maxResponseBytes",
            "ipc.maxSearchPerMinute",
            "ipc.maxPauseS",
            "ipc.idleTimeoutS",
        ],
        "notifications" => &[
            "notifications.show.fallbackOcr",
            "notifications.show.fallbackWhisper",
            "notifications.show.fallbackDevice",
            "notifications.show.fallbackOther",
            "notifications.show.bypassHint",
            "notifications.show.modelUpdate",
            "notifications.show.updateInstalled",
        ],
        "ai" => &["ai.localApi", "ai.dailyRequests", "ai.dailyTokens"],
        _ => &[],
    }
}

pub fn joined_rows(key: &str) -> &'static [&'static str] {
    match key {
        "retention.progressiveAfterDays" => &["retention.progressiveOverDays"],
        "privacy.searchHistory" => &["privacy.searchHistoryMax"],
        "ipc.defaultResults" => &["ipc.maxResults"],
        "ipc.workWhileLocked" => &["security.unlockTimeoutMin"],
        "ai.chatMaxHits" => &["ai.chatMaxImages"],
        "replay.resolution" => &["replay.scalePercent"],
        "integrations.homeAssistant" => &["integrations.homeAssistantUrl"],
        "integrations.localApi" => &["integrations.localApiPort"],
        _ => &[],
    }
}

pub fn joined_switches(key: &str) -> &'static [&'static str] {
    match key {
        "notifications.show.capturePaused" => {
            &["notifications.show.captureStalled", "notifications.show.ocrDropped"]
        }
        "notifications.show.fallbackOcr" => &[
            "notifications.show.fallbackWhisper",
            "notifications.show.fallbackDevice",
            "notifications.show.fallbackOther",
        ],
        _ => &[],
    }
}

pub fn row_of(key: &'static str) -> &'static str {
    ALL_SETTINGS
        .iter()
        .find(|d| joined_rows(d.key).contains(&key) || joined_switches(d.key).contains(&key))
        .map_or(key, |d| d.key)
}

pub fn joined_row_shown(key: &str, s: &Settings) -> bool {
    match key {
        "retention.progressiveOverDays" => s.retention.progressive_after_days > 0,
        _ => find_descriptor(key).is_some_and(|d| d.is_enabled(s)),
    }
}

pub fn count_rows(keys: &[&'static str]) -> usize {
    let mut rows: Vec<&str> = keys.iter().map(|k| if joined_switches(row_of(k)).is_empty() { *k } else { row_of(k) }).collect();
    rows.sort_unstable();
    rows.dedup();
    rows.len()
}

pub fn heading_above(key: &str) -> Option<&'static str> {
    Some(match key {
        "security.requireUnlock" => "Unlock",
        "security.foregroundRelockMin" => "Lock again",
        "security.keyProtection" => "Protection",
        "ipc.enabled" => "Scripts and programs",
        "ipc.workWhileLocked" => "While the history is locked",
        "notifications.show.capturePaused" => "Capture and replays",
        "notifications.show.privacy" => "Privacy and security",
        "notifications.show.updateAvailable" => "Updates",
        _ => return None,
    })
}

pub fn is_advanced(d: &SettingDescriptor) -> bool {
    ADVANCED_ROWS.contains(&d.key) || advanced_rows(d.group).contains(&d.key)
}

pub fn is_own_choice(d: &SettingDescriptor, s: &Settings) -> bool {
    if br_contracts::performance::MODE_KEYS.contains(&d.key) {
        return s.performance.custom.iter().any(|c| c == d.key);
    }
    raw_value(s, d) != raw_value(&Settings::default(), d)
}

fn raw_value(s: &Settings, d: &SettingDescriptor) -> String {
    match d.kind {
        SettingKind::Bool | SettingKind::ReadOnlyBool => get_bool(s, d.key).to_string(),
        SettingKind::Int | SettingKind::IntChoice => get_int(s, d.key).to_string(),
        SettingKind::Double => get_double(s, d.key).to_string(),
        SettingKind::StringList => get_string_list(s, d.key).join("\n"),
        SettingKind::IntList => format!("{:?}", get_int_list(s, d.key)),
        _ => get_string(s, d.key),
    }
}

pub fn on_page(d: &SettingDescriptor, group: &str) -> bool {
    d.group == group || (group == "performance" && QUALITY_KEYS.contains(&d.key))
}

#[cfg(not(test))]
static NO_BATTERY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    static NO_BATTERY: std::sync::atomic::AtomicBool = const { std::sync::atomic::AtomicBool::new(false) };
}

pub fn note_battery(has: bool) {
    let set = |none: &std::sync::atomic::AtomicBool| none.store(!has, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(test))]
    set(&NO_BATTERY);
    #[cfg(test)]
    NO_BATTERY.with(set);
}

pub fn has_battery() -> bool {
    let get = |none: &std::sync::atomic::AtomicBool| !none.load(std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(test))]
    return get(&NO_BATTERY);
    #[cfg(test)]
    NO_BATTERY.with(get)
}

pub const PAGE_KEYS: &[(&str, &str)] = &[
    ("performance.deviceOrder", "performance"),
    ("performance.limitCpu", "performance"),
    ("performance.", "performance"),
    ("hotkeys.", "shortcuts"),
    ("update.auto", "about"),
    ("developer.mode", "about"),
    ("inference.fake", "about"),
    ("inference.edition", "models"),
    ("ocr.model", "models"),
    ("security.osIntegrity", "osIntegrity"),
    ("mcp.tools", "mcpTools"),
    ("mcp.fullImages", "mcpTools"),
    ("security.bypass", "security"),
    ("ipc.readClients", "ipc"),
    ("ipc.readBlocked", "ipc"),
    ("notifications.muted", "notifications"),
    ("gate.outsideClients", "gate"),
    ("gate.outsideBlocked", "gate"),
];

#[cfg(test)]
pub const HIDDEN_KEYS: &[&str] = &[
    "inference.amdExperimental",
    "performance.hardwareMoved",
    "inference.runtime",
    "ui.hardwareNotice",
    "ui.onboarded",
    "ui.donateShown",
    "ui.whatsNewSeen",
    "replay.notify",
    "ai.localCloudModel",
    "ai.localCheckedModel",
    "ui.donateHidden",
    "ui.noticesHidden",
    "ui.noticesSnoozed",
    "ui.bypassNotice",
    "ui.settingsCollapsed",
    "inference.residencyEnabled",
    "capture.consented",
    "keyframes.thumbCacheMb",
    "audio.maxSegmentS",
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
            Self::Sub(s) | Self::Setting { sub: s, .. } => category_of_sub(s)
                .or_else(|| related_parent(s).and_then(|(p, _)| category_of_sub(p.id))),
        };
        found.unwrap_or(&SETTINGS_CATEGORIES[0])
    }

    pub fn page(&self) -> Self {
        match *self {
            Self::Setting { sub, .. } => Self::Sub(sub),
            r => r,
        }
    }

    pub fn opened(self) -> Self {
        match self {
            Self::Category(c) => category(c).and_then(SettingsCategory::only_page).map_or(self, Self::Sub),
            r => r,
        }
    }

    pub fn crumbs(&self) -> Vec<(SettingsRoute, &'static str)> {
        let cat = self.category();
        let mut out = vec![(Self::Category(cat.id), tr(cat.label))];
        if cat.only_page().is_some() {
            return out;
        }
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
        return SettingsRoute::Category(c.id).opened();
    }
    let p = renamed_group(p).unwrap_or(p);
    if let Some(g) = SETTINGS_NAV_GROUPS.iter().find(|g| g.id.eq_ignore_ascii_case(p)) {
        return SettingsRoute::Sub(g.id);
    }
    match SUB_CATEGORIES.iter().find(|s| s.id.eq_ignore_ascii_case(p)) {
        Some(s) => SettingsRoute::Sub(s.id),
        None => first,
    }
}

pub fn page_of_route(route: SettingsRoute) -> Option<(crate::args::Page, Option<String>)> {
    match route.opened().sub().and_then(sub_category)?.target {
        SubTarget::ShellPage(p) | SubTarget::MainPage(p) => Some((p, None)),
        SubTarget::Guide(place) => Some((crate::args::Page::Help, Some(place.to_string()))),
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
    let old = [OLD_CATEGORY, OLD_INFERENCE_PAGES];
    let known = || SETTINGS_CATEGORIES.iter().map(|c| (c.id, c.subs)).chain(old);
    let (id, _) = known().find(|(id, _)| norm(id) == norm(cat))?;
    let Some(sub) = parts.next() else {
        let route = resolve_route(Some(id));
        return page_of_route(route).or_else(|| Some((Page::Settings, Some(id.to_string()))));
    };
    let s = known().filter(|k| k.0 == id).flat_map(|k| k.1).copied().find(|s| norm(s) == norm(sub))?;
    let s = renamed_group(s).unwrap_or(s);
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
        return Some(p);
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub route: SettingsRoute,
    pub label: String,
    pub path: String,
    pub score: u8,
}

pub const PAGE_SEARCH: &[(&str, &str)] = &[
    ("models", "OCR model, search model, speech model, Whisper, Lite, Full, download"),
    ("about", "update, version, changelog, Developer Mode"),
    ("backup", "backup, restore, export history, new PC, brarchive, password, move"),
    ("osIntegrity", "backdoor, startup, autorun, services, scheduled tasks"),
    ("audit", "audit log, history of sends, assistants, MCP calls"),
    ("log", "log level, export logs, copy diagnostics"),
    ("feedback", "report a problem, bug, idea, feature request, contact, email, GitHub issues"),
    ("help", "help, manual, instructions, questions"),
    ("mcpTools", "MCP tools, approvals, full images"),
    ("security", "bypass permissions, without asking, approval"),
    ("ipc", "programs that may read your history, blocked programs, approval"),
    (
        "performance",
        "performance mode, slow, fast, lag, hot, fan, background, NPU, GPU, graphics card, processor, power and load, memory limit, benchmark",
    ),
    ("audio", "sound, voice, talk, calls"),
];

pub const SECTIONS: &[(&str, &str)] = &[
    ("security.bypass", "Bypass permissions"),
    ("ipc.readClients", "Programs that may read your history"),
    ("performance.deviceOrder", "Order of the hardware"),
    ("performance.limitCpu", "Auto-rebalancing Advanced Settings"),
];

const EXACT: u8 = 8;
const STARTS_WITH_WORD: u8 = 7;
const WORD_IN_NAME: u8 = 6;
const NAME_STARTS: u8 = 5;
const IN_NAME: u8 = 4;
const PAGE_ABOUT_IT: u8 = 3;
const NOTIFICATION: u8 = 2;
const DESCRIBED: u8 = 1;

fn has_word(text: &str, query: &str) -> bool {
    let no_spaces = query.starts_with(|c: char| c >= '\u{2E80}');
    text.match_indices(query).any(|(at, _)| no_spaces || !text[..at].ends_with(char::is_alphanumeric))
}

pub fn is_whole_word(text: &str, word: &str) -> bool {
    let text = text.to_lowercase();
    text.match_indices(word).any(|(at, _)| {
        let (before, after) = (&text[..at], &text[at + word.len()..]);
        !before.ends_with(char::is_alphanumeric) && !after.starts_with(char::is_alphanumeric)
    })
}

fn search_score(query: &str, page: bool, labels: &[&str], extra: &[&str]) -> u8 {
    let name = |l: &&str| {
        let l = l.to_lowercase();
        if l == query {
            EXACT
        } else if is_whole_word(&l, query) {
            if l.starts_with(query) { STARTS_WITH_WORD } else { WORD_IN_NAME }
        } else if l.starts_with(query) {
            NAME_STARTS
        } else if has_word(&l, query) {
            IN_NAME
        } else {
            0
        }
    };
    let described = |e: &&str| {
        let e = e.to_lowercase();
        if page && has_word(&e, query) {
            PAGE_ABOUT_IT
        } else if e.contains(query) {
            DESCRIBED
        } else {
            0
        }
    };
    labels.iter().map(name).max().filter(|s| *s > 0).or_else(|| extra.iter().map(described).max()).unwrap_or(0)
}

pub fn search_settings(query: &str, max: usize) -> Vec<SearchHit> {
    search_settings_in(query, max, &|en| tr(en))
}

pub fn search_whole_word(word: &str) -> Vec<SearchHit> {
    let word = word.to_lowercase();
    let targets = shown_targets();
    let named = |hit: &SearchHit| {
        targets.iter().any(|t| t.route == hit.route && [tr(t.label), tr(t.words)].iter().any(|text| is_whole_word(text, &word)))
    };
    search_settings(&word, usize::MAX).into_iter().filter(named).collect()
}

#[derive(Debug, Clone, Copy)]
pub struct SearchTarget {
    pub route: SettingsRoute,
    pub label: &'static str,
    pub description: &'static str,
    pub words: &'static str,
}

pub fn search_targets() -> Vec<SearchTarget> {
    let mut out: Vec<SearchTarget> = ALL_SETTINGS
        .iter()
        .filter(|d| d.key != "privacy.nsfwFilter")
        .map(|d| SearchTarget {
            route: SettingsRoute::Setting { sub: d.group, key: d.key },
            label: d.label,
            description: d.description.unwrap_or(""),
            words: d.key,
        })
        .collect();
    out.extend(SECTIONS.iter().filter_map(|(key, label)| {
        let route = SettingsRoute::Setting { sub: sub_of_key(key)?, key };
        Some(SearchTarget { route, label, description: "", words: key })
    }));
    out.extend(SUB_CATEGORIES.iter().filter_map(|s| {
        let label = match SETTINGS_NAV_GROUPS.iter().find(|g| g.id == s.id) {
            Some(g) => g.label,
            None => related_parent(s.id)?.1,
        };
        let words = PAGE_SEARCH.iter().find(|(id, _)| *id == s.id).map_or("", |(_, w)| *w);
        Some(SearchTarget { route: SettingsRoute::Sub(s.id), label, description: s.description, words })
    }));
    out.extend(SETTINGS_CATEGORIES.iter().filter(|c| c.only_page().is_none()).map(|c| SearchTarget {
        route: SettingsRoute::Category(c.id),
        label: c.label,
        description: "",
        words: "",
    }));
    out.extend(SHORTCUT_SPECS.iter().map(|s| SearchTarget {
        route: SettingsRoute::Setting { sub: "shortcuts", key: s.key },
        label: s.label,
        description: s.description,
        words: "",
    }));
    out
}

pub fn shown_targets() -> Vec<SearchTarget> {
    let mut out = search_targets();
    if !has_battery() {
        out.retain(|t| match t.route {
            SettingsRoute::Setting { key, .. } => find_descriptor(key).is_none_or(|d| !d.needs_battery),
            _ => true,
        });
    }
    out
}

pub fn search_path(route: SettingsRoute, tr: &dyn Fn(&'static str) -> &'static str) -> String {
    let own = route.category();
    let category = tr(own.label);
    match route {
        SettingsRoute::Category(_) => tr("Settings").to_string(),
        SettingsRoute::Sub(sub) if own.only_page() == Some(sub) => tr("Settings").to_string(),
        SettingsRoute::Setting { sub, .. } if own.only_page() == Some(sub) => category.to_string(),
        SettingsRoute::Sub(_) => category.to_string(),
        SettingsRoute::Setting { sub, key } => match SETTINGS_NAV_GROUPS.iter().find(|g| g.id == sub) {
            Some(g) if advanced_rows(sub).contains(&key) => format!("{category} > {} > {}", tr(g.label), tr("Advanced")),
            Some(g) => format!("{category} > {}", tr(g.label)),
            None => category.to_string(),
        },
    }
}

pub fn hit_of(route: SettingsRoute) -> Option<SearchHit> {
    let t = shown_targets().into_iter().find(|t| t.route == route)?;
    Some(SearchHit { route, label: tr(t.label).to_string(), path: search_path(route, &|en| tr(en)), score: 0 })
}

pub fn dev_mode_locks(key: &str, dev_active: impl FnOnce() -> bool) -> bool {
    matches!(key, "security.requireUnlock" | "security.unlockMethod") && dev_active()
}

pub fn shown_bool(key: &str, from: &Settings, s: &Settings, dev_active: impl FnOnce() -> bool) -> bool {
    super::edition::shown_on(key, get_bool(from, key), s) && !dev_mode_locks(key, dev_active)
}

// PRIVACY: free text, paths and lists can hold names, addresses or credentials, so a result never shows them.
pub fn state_text(route: SettingsRoute, saved: &Settings, in_force: impl Fn(&str) -> Option<Settings>, dev_active: bool) -> Option<String> {
    let SettingsRoute::Setting { key, .. } = route else {
        return None;
    };
    let on_off = |on: bool| tr(if on { "On" } else { "Off" }).to_string();
    let key = if NSFW_MAIN_KEYS.contains(&key) { shown_row(key, saved) } else { key };
    if !nsfw_row_shown(key, saved) {
        return None;
    }
    let s = &in_force(key).unwrap_or_else(|| saved.clone());
    if key == "privacy.nsfwLevel" && !s.privacy.nsfw_filter {
        return Some(on_off(false));
    }
    let d = ALL_SETTINGS.iter().find(|d| d.key == key)?;
    let chosen = |value: String| d.choices.iter().find(|c| c.value.eq_ignore_ascii_case(&value)).map(|c| choice_label(key, c).to_string());
    match d.kind {
        SettingKind::Bool => Some(on_off(shown_bool(key, s, saved, || dev_active))),
        SettingKind::ReadOnlyBool => Some(tr(if get_bool(s, key) { "Yes" } else { "No" }).to_string()),
        SettingKind::Choice if dev_mode_locks(key, || dev_active) => None,
        SettingKind::Choice => chosen(get_string(s, key)),
        SettingKind::IntChoice => chosen(get_int(s, key).to_string()).or_else(|| Some(get_int(s, key).to_string())),
        SettingKind::Int => Some(crate::i18n::group_int(get_int(s, key))),
        SettingKind::Double => Some(format_num(get_double(s, key))),
        SettingKind::Text | SettingKind::Path | SettingKind::StringList | SettingKind::IntList | SettingKind::Adapter => None,
    }
}

pub(crate) fn search_settings_in(
    query: &str,
    max: usize,
    tr: &dyn Fn(&'static str) -> &'static str,
) -> Vec<SearchHit> {
    let q = query.trim().to_lowercase();
    if q.is_empty() || max == 0 {
        return Vec::new();
    }
    let mut hits: Vec<SearchHit> = shown_targets()
        .into_iter()
        .filter_map(|t| {
            let page = matches!(t.route, SettingsRoute::Sub(_));
            let score = search_score(&q, page, &[tr(t.label), t.label], &[tr(t.description), t.description, tr(t.words), t.words]);
            let notification = matches!(t.route, SettingsRoute::Setting { sub: "notifications", .. });
            let score = if notification && score < EXACT { score.min(NOTIFICATION) } else { score };
            (score > 0).then(|| SearchHit {
                route: t.route,
                label: tr(t.label).to_string(),
                path: search_path(t.route, tr),
                score,
            })
        })
        .collect();
    hits.sort_by_key(|h| (std::cmp::Reverse(h.score), matches!(h.route, SettingsRoute::Setting { .. })));
    lead_to_feedback(&q, &mut hits);
    hits.truncate(max);
    hits
}

fn lead_to_feedback(query: &str, hits: &mut Vec<SearchHit>) {
    let Some(place) = br_wiki::feedback_section(query) else {
        return;
    };
    let Some(sub) = SUB_CATEGORIES.iter().find(|s| matches!(s.target, SubTarget::Guide(p) if p == place)) else {
        return;
    };
    let Some(page) = hit_of(SettingsRoute::Sub(sub.id)) else {
        return;
    };
    hits.retain(|h| h.route != page.route);
    let named = |h: &SearchHit| h.score >= IN_NAME && matches!(h.route, SettingsRoute::Setting { .. });
    hits.sort_by_key(|h| !named(h));
    hits.insert(hits.iter().filter(|h| named(h)).count(), page);
}

pub fn renamed_group(id: &str) -> Option<&'static str> {
    if id.eq_ignore_ascii_case("retention") {
        Some("storage")
    } else if id.eq_ignore_ascii_case("keyframes") {
        Some("capture")
    } else if id.eq_ignore_ascii_case("index") {
        Some("ocr")
    } else if id.eq_ignore_ascii_case("update") {
        Some("about")
    } else if ["inference", "governance", "bench"].iter().any(|old| id.eq_ignore_ascii_case(old)) {
        Some("performance")
    } else if id.eq_ignore_ascii_case(OLD_CATEGORY.0) {
        Some("feedback")
    } else {
        None
    }
}

pub const PAGE_GROUPS: [(&str, crate::args::Page); 4] = [
    ("shortcuts", crate::args::Page::Shortcuts),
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
    pub needs_battery: bool,
}

impl SettingDescriptor {
    pub fn is_wide(&self) -> bool {
        matches!(self.kind, SettingKind::StringList | SettingKind::Path)
    }

    pub fn is_enabled(&self, s: &Settings) -> bool {
        if crate::views::edition::key_reason(self.key, s).is_some() {
            return false;
        }
        self.gate_open(s)
    }

    fn gate_open(&self, s: &Settings) -> bool {
        if self.key.starts_with("privacy.nsfw") && !NSFW_MAIN_KEYS.contains(&self.key) && !nsfw_row_shown(self.key, s) {
            return false;
        }
        if self.key == "ipc.allowClients" && s.integrations.local_api {
            return true;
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
                        tr("Most results per search").to_string()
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
    SettingChoice { value: "high-contrast", label: "High Contrast" },
    SettingChoice { value: "catppuccin-latte", label: "Catppuccin Latte" },
    SettingChoice { value: "catppuccin-frappe", label: "Catppuccin Frappé" },
    SettingChoice { value: "catppuccin-macchiato", label: "Catppuccin Macchiato" },
    SettingChoice { value: "catppuccin-mocha", label: "Catppuccin Mocha" },
];

pub fn choice_label(key: &str, c: &SettingChoice) -> &'static str {
    if key == "ui.language" && c.value != "auto" {
        c.label
    } else {
        tr(c.label)
    }
}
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

const CHOICES_MOTION: &[SettingChoice] = &[
    SettingChoice { value: "system", label: "Follow Windows" },
    SettingChoice { value: "full", label: "Full" },
    SettingChoice { value: "reduced", label: "Reduced" },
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
    SettingChoice { value: "auto", label: "Automatic" },
    SettingChoice { value: "large-v3-turbo", label: "Large v3 Turbo (822 MB)" },
    SettingChoice { value: "small", label: "Small (about 250 MB)" },
    SettingChoice { value: "base", label: "Base (about 80 MB)" },
];
const CHOICES_NSFW_DEV: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic" },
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
    SettingChoice { value: "auto", label: "Automatic" },
    SettingChoice { value: "npu", label: "NPU" },
    SettingChoice { value: "igpu", label: "Integrated GPU" },
    SettingChoice { value: "gpu", label: "Graphics card" },
    SettingChoice { value: "cpu", label: "CPU" },
];
const CHOICES_OCR_PRECISION: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic" },
    SettingChoice { value: "fp32", label: "Full (fp32)" },
    SettingChoice { value: "fp16", label: "Half (fp16)" },
    SettingChoice { value: "int8", label: "int8" },
];
const CHOICES_NER_PRECISION: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic" },
    SettingChoice { value: "full", label: "Full" },
    SettingChoice { value: "int8", label: "INT8" },
];
const CHOICES_AMD_MODE: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic" },
    SettingChoice { value: "on", label: "On" },
    SettingChoice { value: "off", label: "Off" },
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
    SettingChoice { value: "local", label: "Local AI (on this PC)" },
];
const CHOICES_AI_LOCAL_API: &[SettingChoice] = &[
    SettingChoice { value: "openai", label: "OpenAI-compatible (/v1)" },
    SettingChoice { value: "ollama", label: "Ollama native (/api)" },
];
const CHOICES_AI_SHARE: &[SettingChoice] = &[
    SettingChoice { value: "textImages", label: "Text and images" },
    SettingChoice { value: "text", label: "Text only (redacted)" },
    SettingChoice { value: "metadata", label: "Time, app and site only" },
];

pub const ALL_SETTINGS: &[SettingDescriptor] = &[
    SettingDescriptor {
        key: "ui.language", group: "appearance", kind: SettingKind::Choice,
        label: "Language",
        description: Some("Language of the BetterRecall windows. Dates, times and numbers follow the Windows Regional Format."),
        min: None, max: None, choices: CHOICES_LANGUAGE, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ui.theme", group: "appearance", kind: SettingKind::Choice,
        label: "Theme",
        description: Some("Windows light or dark, or a Catppuccin flavor, for the BetterRecall windows. The tray icon follows the taskbar."),
        min: None, max: None, choices: CHOICES_THEME, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ui.catppuccinAccent", group: "appearance", kind: SettingKind::Choice,
        label: "Catppuccin accent",
        description: Some("Accent color for the Catppuccin themes. The Windows themes use the system accent."),
        min: None, max: None, choices: CHOICES_CATPPUCCIN_ACCENT, warning: None,
        enabled_when: Some(("ui.theme", "catppuccin-*")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ui.motion", group: "appearance", kind: SettingKind::Choice,
        label: "Animations",
        description: Some("Reduced keeps changes instant. Follow Windows uses Settings > Accessibility > Visual effects > Animation effects."),
        min: None, max: None, choices: CHOICES_MOTION, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ui.searchAlwaysOnTop", group: "appearance", kind: SettingKind::Bool,
        label: "Search window on top",
        description: Some("Keep the search window above other windows while it is open."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ui.homeLatest", group: "appearance", kind: SettingKind::Bool,
        label: "Latest captures on Home",
        description: Some("Shows your newest captures on Home while the history is unlocked."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ui.startMinimized", group: "appearance", kind: SettingKind::Bool,
        label: "Start minimized",
        description: Some("When BetterRecall starts, show only the tray icon. Off opens Home."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "capture.enabled", group: "capture", kind: SettingKind::Bool,
        label: "Capture the screen",
        description: Some("Takes pictures of the screen when something changes. Instant replay has its own switch."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "keyframes.enabled", group: "capture", kind: SettingKind::Bool,
        label: "Keep the pictures",
        description: Some("When off, pictures are deleted after indexing, and older results show only time, app and title."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "capture.intervalMs", group: "capture", kind: SettingKind::Double,
        label: "Time between captures (seconds)",
        description: Some("While the screen changes, a picture is taken this often."),
        min: Some(0.5), max: Some(60.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "capture.eventTriggers", group: "capture", kind: SettingKind::Bool,
        label: "Capture on events",
        description: Some("Also take a picture on app switch, scroll stop and typing pause."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "capture.monitors", group: "capture", kind: SettingKind::IntList,
        label: "Monitors",
        description: Some("Pictures are taken of the monitors checked here."),
        min: Some(0.0), max: Some(63.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "capture.pauseOnFullscreen", group: "capture", kind: SettingKind::Bool,
        label: "Pause in full-screen apps",
        description: Some("Takes no pictures and does no indexing while a game or presentation is full screen."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "capture.maxWidth", group: "capture", kind: SettingKind::Int,
        label: "Largest picture width (px)",
        description: Some("Pictures are scaled down to this width, and to 75 % of it while the processor is busy. Small colored text can then be blurred."),
        min: Some(640.0), max: Some(3840.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "capture.dhashThreshold", group: "capture", kind: SettingKind::Int,
        label: "Change of the whole layout (0 to 32)",
        description: Some("Also keeps a screen whose layout changed this much. 0 turns this off."),
        min: Some(0.0), max: Some(32.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "capture.dirtyMinPercent", group: "capture", kind: SettingKind::Double,
        label: "Minimum change (%)",
        description: Some("At each interval, a screen is kept when at least this much of it changed. Changed text counts five times. Screens from Capture on events do not need it."),
        min: Some(0.0), max: Some(100.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "capture.ignoreWallpaper", group: "capture", kind: SettingKind::Bool,
        label: "Ignore moving wallpapers",
        description: Some("Movement on the desktop alone does not save a new picture."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "keyframes.format", group: "capture", kind: SettingKind::Choice,
        label: "Picture format",
        description: Some("New pictures only; stored ones keep their format. AVIF is about 30% smaller than WebP for the same look."),
        min: None, max: None, choices: CHOICES_KF_FORMAT, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "keyframes.quality", group: "capture", kind: SettingKind::Int,
        label: "Picture quality (30 to 95)",
        description: None,
        min: Some(30.0), max: Some(95.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.enabled", group: "replay", kind: SettingKind::Bool,
        label: "Instant replay",
        description: Some("Keep the last minutes of screen and desktop audio in memory."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.seconds", group: "replay", kind: SettingKind::Int,
        label: "Replay length (seconds)",
        description: None,
        min: Some(15.0), max: Some(600.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.audio", group: "replay", kind: SettingKind::Bool,
        label: "Record sound in replays",
        description: Some("The sound this PC plays, muted for excluded apps."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.duringFullscreen", group: "replay", kind: SettingKind::Bool,
        label: "Keep recording in full-screen apps",
        description: None,
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.searchable", group: "replay", kind: SettingKind::Bool,
        label: "Search saved replays",
        description: Some("When a replay is saved, a frame every few seconds is added to search as a Replay match that opens the replay at that moment."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.encryptExports", group: "replay", kind: SettingKind::Bool,
        label: "Encrypt saved replays",
        description: Some("Saved replays are encrypted on disk."),
        min: None, max: None, choices: &[],
        warning: Some("When off, saved replays are written as plain MP4 files that anyone with access to the folder can watch."),
        enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.exportDir", group: "replay", kind: SettingKind::Path,
        label: "Folder for unencrypted replays",
        description: Some("Used only when saved replays are not encrypted. Empty uses the BetterRecall data folder."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.fps", group: "replay", kind: SettingKind::IntChoice,
        label: "Replay frame rate",
        description: None,
        min: None, max: None, choices: CHOICES_REPLAY_FPS, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.layout", group: "replay", kind: SettingKind::Choice,
        label: "Layout",
        description: Some("Composited records all monitors as one video with one encoder: least CPU and memory. Per monitor records one video per monitor at full quality, with one encoder each, so it uses more CPU and memory."),
        min: None, max: None, choices: CHOICES_REPLAY_LAYOUT, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.resolution", group: "replay", kind: SettingKind::Choice,
        label: "Resolution",
        description: Some("Height of each encoded video. The aspect ratio is kept and video is never scaled up."),
        min: None, max: None, choices: CHOICES_REPLAY_RES, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.scalePercent", group: "replay", kind: SettingKind::Int,
        label: "Replay size (%)",
        description: Some("Size of the video compared with the screen."),
        min: Some(25.0), max: Some(100.0), choices: &[], warning: None,
        enabled_when: Some(("replay.resolution", "scale")), needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.bitrateKbps", group: "replay", kind: SettingKind::Int,
        label: "Bitrate per encoded video (kbps)",
        description: Some("For the whole canvas in Composited layout, or for each monitor in Per monitor layout. Higher uses more memory."),
        min: Some(500.0), max: Some(50000.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.sampleSeconds", group: "replay", kind: SettingKind::Int,
        label: "Seconds between replay frames",
        description: Some("Smaller finds more moments and uses more space."),
        min: Some(2.0), max: Some(60.0), choices: &[], warning: None,
        enabled_when: Some(("replay.searchable", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.encoder", group: "performance", kind: SettingKind::Choice,
        label: "Encoder",
        description: Some("Hardware video codec. Automatic tries AV1, then HEVC, then H.264."),
        min: None, max: None, choices: CHOICES_REPLAY_ENC, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "replay.encoderAdapter", group: "performance", kind: SettingKind::Adapter,
        label: "Encoder graphics adapter",
        description: Some("Automatic uses the GPU your monitors are connected to. Or pick an adapter, or type part of its name."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.nsfwPrecision", group: "performance", kind: SettingKind::Choice,
        label: "Image filter precision",
        description: Some("On an NPU, the filter always uses fp16. A build that is not installed downloads after Save."),
        min: None, max: None, choices: engine_choice::CHOICES_NSFW_PRECISION, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.nsfwDevice", group: "performance", kind: SettingKind::Choice,
        label: "Device for the image filter",
        description: Some("Automatic lets BetterRecall choose. If the chosen device fails, the CPU is used."),
        min: None, max: None, choices: CHOICES_NSFW_DEV, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.nsfwGpuAdapter", group: "performance", kind: SettingKind::Adapter,
        label: "Graphics card for the image filter",
        description: Some("Automatic picks the first graphics card that is not integrated. Or pick one, or type part of its name."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("privacy.nsfwDevice", "gpu")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ocr.device", group: "performance", kind: SettingKind::Choice,
        label: "Device for text recognition",
        description: Some("Automatic lets BetterRecall choose. If the chosen device fails, the CPU is used."),
        min: None, max: None, choices: CHOICES_OCR_DEV, warning: None,
        enabled_when: Some(("ocr.engine", "onnx")), needs_battery: false,
    },

    SettingDescriptor {
        key: "inference.device", group: "performance", kind: SettingKind::Choice,
        label: "Device for search and speech",
        description: Some("Automatic lets BetterRecall choose. If the chosen device fails, the CPU is used."),
        min: None, max: None, choices: CHOICES_INF_DEV, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "inference.gpuAdapter", group: "performance", kind: SettingKind::Adapter,
        label: "Graphics card for search and speech",
        description: Some("Which GPU to use when Device is GPU. Automatic uses the integrated GPU through OpenVINO when there is one, else the first graphics card. OpenVINO runs only on Intel graphics, so another graphics card is used only by DirectML runtimes."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("inference.device", "gpu")), needs_battery: false,
    },

    SettingDescriptor {
        key: "inference.laptopMode", group: "performance", kind: SettingKind::Choice,
        label: "Laptop without a graphics card",
        description: Some("Battery laptops with no graphics card. Chooses when background models use the iGPU; \"NPU, Windows OCR\" without an NPU indexes screens by text only."),
        min: None, max: None, choices: CHOICES_LAPTOP_MODE, warning: None, enabled_when: None, needs_battery: true,
    },

    SettingDescriptor {
        key: AMD_MODE_KEY, group: "performance", kind: SettingKind::Choice,
        label: "AMD graphics (Experimental)",
        description: Some("Automatic uses AMD graphics only when this PC has no other graphics, and turns them off after a fault."),
        min: None, max: None, choices: CHOICES_AMD_MODE, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: AMD_PACKAGES_KEY, group: "performance", kind: SettingKind::Bool,
        label: "AMD packages from Microsoft (Experimental)",
        description: Some("Lets Windows download AMD packages from Microsoft, so models can also run on an AMD NPU. Needs Windows 11 24H2 or later. Not needed for AMD graphics."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some((AMD_MODE_KEY, "on")), needs_battery: false,
    },

    SettingDescriptor {
        key: "inference.embeddingPrecision", group: "performance", kind: SettingKind::Choice,
        label: "Precision of the search model",
        description: Some("Both builds pass the same accuracy tests. INT8 runs on the processor, FP16 also on Intel NPUs and graphics. A build that is not installed downloads after Save."),
        min: None, max: None, choices: engine_choice::CHOICES_EMBEDDING_PRECISION, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ocr.precision", group: "performance", kind: SettingKind::Choice,
        label: "Precision of text recognition",
        description: Some("int8 reads faster but makes a few more mistakes. A build that is not installed downloads after Save."),
        min: None, max: None, choices: CHOICES_OCR_PRECISION, warning: None,
        enabled_when: Some(("ocr.engine", "onnx")), needs_battery: false,
    },

    SettingDescriptor {
        key: "inference.nerPrecision", group: "performance", kind: SettingKind::Choice,
        label: "Precision of name and address detection",
        description: Some("A build that is not installed downloads after Save."),
        min: None, max: None, choices: CHOICES_NER_PRECISION, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "inference.imageTokens", group: "performance", kind: SettingKind::IntChoice,
        label: "Image detail",
        description: Some("Tokens per image. Fewer is faster."),
        min: None, max: None, choices: CHOICES_INF_TOKENS, warning: Some(IMAGE_TOKENS_WARNING), enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "inference.cpuThreads", group: "performance", kind: SettingKind::IntChoice,
        label: "CPU threads for background AI",
        description: Some("Auto uses the efficiency cores where the CPU has them, else a quarter of the logical processors."),
        min: None, max: None, choices: CHOICES_CPU_THREADS, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "inference.idleExitS", group: "performance", kind: SettingKind::Int,
        label: "Stop the model process after idle (seconds)",
        description: None,
        min: Some(10.0), max: Some(3600.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "governance.ecoQos", group: "performance", kind: SettingKind::Bool,
        label: "Efficiency mode",
        description: Some("Run at low priority in Windows efficiency mode."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "governance.deferCpuPercent", group: "performance", kind: SettingKind::Int,
        label: "Wait while the whole processor is busier than (%)",
        description: Some("Counts all programs. BetterRecall's own limit is in Auto-rebalancing Advanced Settings."),
        min: Some(10.0), max: Some(100.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "governance.deferGpuPercent", group: "performance", kind: SettingKind::Int,
        label: "Wait while the whole graphics card is busier than (%)",
        description: Some("Counts all programs. BetterRecall's own limit is in Auto-rebalancing Advanced Settings."),
        min: Some(10.0), max: Some(100.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "governance.gpuYield", group: "performance", kind: SettingKind::Choice,
        label: "When another program uses the GPU for AI or a game",
        description: Some("Programs that load CUDA, DirectML, OpenVINO or similar and use the graphics card (ComfyUI, Stable Diffusion, local LLMs), and full-screen games that use it, get it first: BetterRecall's models move off the GPU and come back a few minutes after the program stops."),
        min: None, max: None, choices: CHOICES_GPU_YIELD, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "governance.pauseOnBattery", group: "performance", kind: SettingKind::Bool,
        label: "Pause indexing on battery",
        description: None,
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: true,
    },

    SettingDescriptor {
        key: "audio.system", group: "audio", kind: SettingKind::Bool,
        label: "Transcribe system audio",
        description: Some("Speech from apps, calls and videos becomes searchable text."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "audio.mic", group: "audio", kind: SettingKind::Bool,
        label: "Transcribe microphone",
        description: Some("Your own speech becomes searchable text."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "audio.language", group: "audio", kind: SettingKind::Text,
        label: "Language",
        description: Some("auto, or a language code such as en, vi or ja."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "audio.whisperModel", group: "models", kind: SettingKind::Choice,
        label: "Speech model",
        description: Some("The smaller model needs less of this PC and makes more mistakes. A model that is not installed downloads after Save."),
        min: None, max: None, choices: CHOICES_WHISPER, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ocr.engine", group: "models", kind: SettingKind::Choice,
        label: "Text recognition engine",
        description: Some("BetterRecall OCR runs on this PC. The full model reads 41 languages in Latin, Chinese, Japanese, Korean, Cyrillic, Greek, Arabic, Thai, Hindi, Tamil and Telugu script. Lite reads Latin script, Chinese and Japanese. Windows uses the text recognition languages installed in Windows. It can miss lines, such as some card numbers. What it misses is not hidden."),
        min: None, max: None, choices: CHOICES_OCR_ENGINE, warning: None,
        enabled_when: Some(("ocr.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "inference.embeddingModel", group: "models", kind: SettingKind::Choice,
        label: "Search model",
        description: Some("Switching to or from SigLIP 2 indexes your whole history again. A model that is not installed downloads after Save."),
        min: None, max: None, choices: engine_choice::CHOICES_EMBEDDING_MODEL, warning: None,
        enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "inference.modelDir", group: "models", kind: SettingKind::Path,
        label: "Model folder",
        description: Some("Empty uses the BetterRecall data folder."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.denyProcesses", group: "privacy", kind: SettingKind::StringList,
        label: "Never capture these apps",
        description: Some("Process names, such as KeePass.exe. Screen and speech are not captured while one of these apps is in front. Its sound is left out of transcripts and muted in replays, also in the background."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.denyPathPrefixes", group: "privacy", kind: SettingKind::StringList,
        label: "Never capture apps in these folders",
        description: Some("Full folder paths. Screen and speech are not captured while an app started from inside them is in front. Its sound is left out of transcripts and muted in replays, also in the background."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.denyTitlePatterns", group: "privacy", kind: SettingKind::StringList,
        label: "Never capture windows whose title contains",
        description: Some("Text such as InPrivate. Screen and speech are not captured while such a window is in front; its background sound can still be captured by system audio."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.browserBadgeDetection", group: "privacy", kind: SettingKind::Bool,
        label: "Detect private browser windows",
        description: Some("Looks for the private-mode badge in Chrome, Edge and Brave. A failed check drops the frame."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.honorDisplayAffinity", group: "privacy", kind: SettingKind::Bool,
        label: "Respect apps that hide from capture",
        description: Some("Skip the keyframe while any visible window asks not to be captured."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.pauseOnLock", group: "privacy", kind: SettingKind::Bool,
        label: "Pause capture while Windows is locked",
        description: None,
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.recordSite", group: "privacy", kind: SettingKind::Bool,
        label: "Record the website",
        description: Some("Store the site of browser captures (host name only, like github.com), read from the address bar of Chromium browsers. Used by the website filter."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.searchHistory", group: "privacy", kind: SettingKind::Bool,
        label: "Search history",
        description: Some("Keep your searches in the encrypted store and show them as recent searches. Turning it off deletes them."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.searchHistoryMax", group: "privacy", kind: SettingKind::Int,
        label: "Searches to keep",
        description: Some("Older searches are forgotten."),
        min: Some(10.0), max: Some(1000.0), choices: &[], warning: None,
        enabled_when: Some(("privacy.searchHistory", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.panicPurgeMinutes", group: "privacy", kind: SettingKind::Int,
        label: "Delete on second Panic press (minutes)",
        description: Some("Panic locks your history at once. Used again within 10 seconds, it also deletes this many recent minutes. 0 keeps stored data."),
        min: Some(0.0), max: Some(1440.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.nsfwFilter", group: "nsfw", kind: SettingKind::Bool,
        label: engine_choice::NSFW_FILTER_LABEL,
        description: Some("Explicit frames are deleted and never indexed."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.nsfwLevel", group: "nsfw", kind: SettingKind::Choice,
        label: engine_choice::NSFW_FILTER_LABEL,
        description: Some(engine_choice::NSFW_LEVEL_DESC),
        min: None, max: None, choices: engine_choice::CHOICES_NSFW_LEVEL, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.nsfwText", group: "nsfw", kind: SettingKind::Bool,
        label: engine_choice::NSFW_TEXT_LABEL,
        description: Some(engine_choice::NSFW_TEXT_DESC),
        min: None, max: None, choices: &[], warning: None, enabled_when: Some(("privacy.nsfwFilter", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.nsfwThreshold", group: "nsfw", kind: SettingKind::Double,
        label: engine_choice::NSFW_THRESHOLD_LABEL,
        description: Some(engine_choice::NSFW_THRESHOLD_DESC),
        min: Some(br_contracts::nsfw::THRESHOLD_MIN), max: Some(br_contracts::nsfw::THRESHOLD_MAX), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.requireTextRecognition", group: "redaction", kind: SettingKind::Bool,
        label: "Save only with text recognition",
        description: Some("While text recognition is not installed, private text cannot be hidden, so new screens are not saved and replays stay black. When off, they are saved without text redaction."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ocr.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.redactPasswords", group: "redaction", kind: SettingKind::Bool,
        label: "Hide passwords",
        description: Some("Black out password boxes in the active window and text after labels such as \"Password:\" in everything BetterRecall saves."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.redactCards", group: "redaction", kind: SettingKind::Bool,
        label: "Hide card numbers",
        description: Some("Black out payment card numbers that pass the Luhn check."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.redactIds", group: "redaction", kind: SettingKind::Bool,
        label: "Hide IBANs and ID numbers",
        description: Some("Black out IBANs, US social security numbers and numbers after labels such as \"ID\", \"passport\" or \"tax number\"."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.redactBirthDates", group: "redaction", kind: SettingKind::Bool,
        label: "Hide birth dates",
        description: Some("Black out dates after labels such as \"Date of birth\"."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.redactEmails", group: "redaction", kind: SettingKind::Bool,
        label: "Hide email addresses",
        description: Some("Black out email addresses. Search no longer finds them."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.redactPhones", group: "redaction", kind: SettingKind::Bool,
        label: "Hide phone numbers",
        description: Some("Black out phone numbers."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.redactNames", group: "redaction", kind: SettingKind::Bool,
        label: "Hide people's names",
        description: Some("Black out names found by the name detector model. Needs text recognition. Can miss names and hide ordinary words."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ocr.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "privacy.redactAddresses", group: "redaction", kind: SettingKind::Bool,
        label: "Hide street addresses",
        description: Some("Black out street addresses, postcodes and cities found by the name detector model. Needs text recognition."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ocr.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ocr.enabled", group: "ocr", kind: SettingKind::Bool,
        label: "Read text in screenshots",
        description: Some("Each kept screenshot is read on this PC. The text is stored encrypted and found by text search. When off, only window titles are searched and only password boxes are hidden."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ocr.languages", group: "ocr", kind: SettingKind::Text,
        label: "Languages",
        description: Some("\"auto\" uses your Windows display languages. Or list codes separated by commas, like \"en, ja, ru\"."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ocr.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "index.dim", group: "ocr", kind: SettingKind::IntChoice,
        label: "Search index detail",
        description: Some("Smaller uses less disk and searches faster, with lower accuracy."),
        min: None, max: None, choices: CHOICES_INDEX_DIM,
        warning: Some("Lowering this shrinks stored vectors in place. Raising it applies to new captures only: older captures cannot be re-embedded unless keyframes are kept."),
        enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "index.weakMatchBelow", group: "ocr", kind: SettingKind::Double,
        label: "Weak match limit",
        description: Some("Results found by meaning with a lower score are marked as weak. 0 turns this off."),
        min: Some(0.0), max: Some(1.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "security.requireUnlock", group: "security", kind: SettingKind::Bool,
        label: "Require unlock to view history",
        description: None,
        min: None, max: None, choices: &[],
        warning: Some("When off, anyone using your signed-in session can search your history without unlocking it."),
        enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "security.unlockMethod", group: "security", kind: SettingKind::Choice,
        label: "Unlock method",
        description: Some("How you open your history. A password works when Windows Hello is not set up."),
        min: None, max: None, choices: CHOICES_UNLOCK_METHOD,
        warning: Some("A password is less secure than Windows Hello. Set the password below before choosing it."),
        enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "security.foregroundRelockMin", group: "security", kind: SettingKind::IntChoice,
        label: "Relock while open after",
        description: Some("Time with no mouse or keyboard input while a BetterRecall window is open, even behind other programs."),
        min: None, max: None, choices: CHOICES_FG_RELOCK, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "security.backgroundRelockMin", group: "security", kind: SettingKind::IntChoice,
        label: "Relock after closing or minimizing",
        description: Some("Time after BetterRecall is closed to the tray or minimized. Instant locks as soon as you close or minimize it. AI apps and scripts can go on reading while \"Keep scripts, MCP and Recall Gate working while BetterRecall locks itself\" is on."),
        min: None, max: None, choices: CHOICES_BG_RELOCK, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "security.lockOnSessionLock", group: "security", kind: SettingKind::Bool,
        label: "Lock the history when Windows is locked",
        description: None,
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "security.keyProtection", group: "security", kind: SettingKind::Choice,
        label: "Key protection",
        description: Some("How the encryption key is protected. Automatic picks the TPM when there is one. Without a TPM there is no security guarantee; a passphrase is the strongest choice then."),
        min: None, max: None, choices: CHOICES_KEY_PROT, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "security.memoryIsolation", group: "security", kind: SettingKind::Bool,
        label: "Memory isolation",
        description: Some("Makes it harder for other programs to read BetterRecall's memory and keeps it out of crash dumps. Programs with administrator rights are not stopped."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "security.excludeOwnWindows", group: "security", kind: SettingKind::Bool,
        label: "Hide BetterRecall windows from capture",
        description: Some("Screenshots, recordings and screen sharing show these windows as empty."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ipc.enabled", group: "ipc", kind: SettingKind::Bool,
        label: "Allow scripts (IPC)",
        description: Some("Opens a local pipe for betterrecall.exe and other programs running as you."),
        min: None, max: None, choices: &[],
        warning: Some(crate::views::settings::IPC_WARNING),
        enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ipc.allowClients", group: "ipc", kind: SettingKind::StringList,
        label: "Programs that may connect",
        description: Some("Full paths of the programs that may connect. Empty lets any program running as you connect. BetterRecall still asks before a program reads your history."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ipc.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ipc.allowControl", group: "ipc", kind: SettingKind::Bool,
        label: "Allow control",
        description: Some("Scripts may pause, resume, save a replay and free the graphics card."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ipc.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ipc.allowPurge", group: "ipc", kind: SettingKind::Bool,
        label: "Allow deleting",
        description: Some("Scripts may delete captures. Needs Allow control."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ipc.allowControl", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ipc.allowThumbnails", group: "ipc", kind: SettingKind::Bool,
        label: "Allow scripts to get screenshots",
        description: Some("Up to 1280 pixels wide."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "mcp.enabled", group: "mcpClients", kind: SettingKind::Bool,
        label: "Allow AI assistants (MCP)",
        description: Some("Lets betterrecall-mcp.exe search your history for an assistant such as Claude Desktop."),
        min: None, max: None, choices: &[],
        warning: Some(crate::views::settings::MCP_WARNING),
        enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ipc.workWhileLocked", group: "ipc", kind: SettingKind::Bool,
        label: "Keep scripts, MCP and Recall Gate working while BetterRecall locks itself",
        description: Some("Pressing Lock or the panic key still stops them."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "security.unlockTimeoutMin", group: "ipc", kind: SettingKind::Int,
        label: "Lock scripts and AI apps after (minutes)",
        description: Some("How long scripts and AI apps can read your history after each unlock."),
        min: Some(1.0), max: Some(1440.0), choices: &[], warning: None,
        enabled_when: Some(("ipc.workWhileLocked", "false")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ipc.pipeName", group: "ipc", kind: SettingKind::Text,
        label: "Connection name (pipe)",
        description: Some("Letters, digits, dot, dash and underscore. Your user SID is added."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ipc.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ipc.maxPauseS", group: "ipc", kind: SettingKind::Double,
        label: "Longest pause by a script (hours)",
        description: None,
        min: Some(0.1), max: Some(168.0), choices: &[], warning: None,
        enabled_when: Some(("ipc.allowControl", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ipc.maxResults", group: "ipc", kind: SettingKind::Int,
        label: "Most results per search",
        description: None,
        min: Some(1.0), max: Some(200.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ipc.defaultResults", group: "ipc", kind: SettingKind::Int,
        label: "Results per search",
        description: Some("When a script or AI app does not ask for a number."),
        min: Some(1.0), max: Some(200.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ipc.maxResponseBytes", group: "ipc", kind: SettingKind::Int,
        label: "Maximum response size (bytes)",
        description: None,
        min: Some(4096.0), max: Some(1048576.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ipc.maxSearchPerMinute", group: "ipc", kind: SettingKind::Int,
        label: "Searches per minute",
        description: Some("All scripts together, and all AI apps together."),
        min: Some(1.0), max: Some(600.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ipc.idleTimeoutS", group: "ipc", kind: SettingKind::Int,
        label: "Idle timeout (seconds)",
        description: None,
        min: Some(10.0), max: Some(3600.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "gate.enabled", group: "gate", kind: SettingKind::Bool,
        label: "Recall Gate",
        description: Some("Runs your rules. When off, no rule runs and no trigger fires."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "gate.protectSystem", group: "gate", kind: SettingKind::Bool,
        label: "Block system changes",
        description: Some("Rules can't change the registry, Windows or device settings, or BetterRecall settings. PowerShell and programs run with low rights. Rules that try are refused when you save or import them, and blocked with a notification when they run."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "gate.allowOutsideTrigger", group: "gate", kind: SettingKind::Bool,
        label: "Let other programs run rules",
        description: Some("Lets allowed scripts and the BetterRecall CLI start a rule with gate run."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "gate.writeFolders", group: "gate", kind: SettingKind::StringList,
        label: "Folders rules can write to",
        description: Some("For steps that write files. Programs and scripts that a rule runs are not limited by this list."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "gate.watchFolders", group: "gate", kind: SettingKind::StringList,
        label: "Folders rules can watch",
        description: Some("For file triggers. They can also watch folders rules can write to. Programs and scripts that a rule runs are not limited by this list."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "gate.screenshotsOut", group: "gate", kind: SettingKind::Bool,
        label: "Let rules send screenshots",
        description: Some("Lets screenshot steps take a screenshot and send it to a file, a local or allowed host, a pipe, or the program that ran the rule. Excluded apps, private windows and explicit images are never sent."),
        min: None, max: None, choices: &[], warning: Some("Turning this on ends BetterRecall's no-network guarantee while rules can reach other hosts."), enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "gate.screenshotsOutConfirm", group: "gate", kind: SettingKind::Bool,
        label: "Ask before each screenshot is sent",
        description: Some("Shows the exact image and where it goes, with Send and Block. No answer in 60 seconds blocks it. Turning this off needs Windows Hello or your password."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("gate.screenshotsOut", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.quietFullscreen", group: "notifications", kind: SettingKind::Bool,
        label: "Quiet during full screen",
        description: Some("No Windows notifications while a full-screen app, game or presentation is in front. Afterwards one notification says how many were held. Windows Do not disturb and Focus silence notifications on their own."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.capturePaused", group: "notifications", kind: SettingKind::Bool,
        label: "New screens are not saved",
        description: Some("The disk or the storage limit is full, Windows gives no screen images, or text recognition keeps failing."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.captureStalled", group: "notifications", kind: SettingKind::Bool,
        label: "Screen capture stopped",
        description: Some("Windows stopped giving BetterRecall screen images."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.ocrDropped", group: "notifications", kind: SettingKind::Bool,
        label: "New screens dropped",
        description: Some("Text recognition keeps failing, so new screens are not saved."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.replaySaved", group: "notifications", kind: SettingKind::Bool,
        label: "Replay saved",
        description: Some("An instant replay was saved. Clicking it opens the replay list."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.replayFailed", group: "notifications", kind: SettingKind::Bool,
        label: "Replay not saved",
        description: Some("An instant replay could not be saved."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.hardware", group: "notifications", kind: SettingKind::Bool,
        label: "AI models and hardware",
        description: Some("The AI models need more than this PC may give them, or their device choices were changed by an update."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.privacy", group: "notifications", kind: SettingKind::Bool,
        label: "Privacy restored or changed",
        description: Some("Privacy settings were changed outside BetterRecall and restored, or privacy protection was lowered."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.panic", group: "notifications", kind: SettingKind::Bool,
        label: "Panic",
        description: Some("What Panic did, and how to delete recent minutes."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.recallGate", group: "notifications", kind: SettingKind::Bool,
        label: "Recall Gate",
        description: Some("Rule notify steps, rules restored or set aside, blocked steps and rules waiting for unlock."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.developerMode", group: "notifications", kind: SettingKind::Bool,
        label: "Developer Mode",
        description: Some("Developer Mode was turned on or off."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.updateAvailable", group: "notifications", kind: SettingKind::Bool,
        label: "Update available",
        description: Some("A new version of BetterRecall is available. Shown once after each start."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.securityUpdate", group: "notifications", kind: SettingKind::Bool,
        label: "Security update",
        description: Some("An update that replaces a withdrawn signing key is downloading on a metered connection."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.updateFailed", group: "notifications", kind: SettingKind::Bool,
        label: "Update failed",
        description: Some("A new version could not be installed, or it does not record. Shown once for each version. The About page always shows the last result."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.fallbackOcr", group: "notifications", kind: SettingKind::Bool,
        label: "Running on a fallback",
        description: Some("Windows OCR stands in for BetterRecall OCR, the speech model won't load, an AI model moved to another device, or another part keeps failing."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.fallbackWhisper", group: "notifications", kind: SettingKind::Bool,
        label: "Fallback: speech to text",
        description: Some("The speech model won't load, so audio is not turned into text."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.fallbackDevice", group: "notifications", kind: SettingKind::Bool,
        label: "Fallback: graphics device",
        description: Some("An AI model kept failing on a device and now runs on another one."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.fallbackOther", group: "notifications", kind: SettingKind::Bool,
        label: "Fallback: other",
        description: Some("Another part of BetterRecall keeps failing and runs on a fallback."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.bypassHint", group: "notifications", kind: SettingKind::Bool,
        label: "A program asks often",
        description: Some("You approved the same program 5 times in a minute. A click opens the choice to block it or to allow it for 5 minutes."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.modelUpdate", group: "notifications", kind: SettingKind::Bool,
        label: "New AI models",
        description: Some("An automatic update downloads new AI models. They replace the old ones."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "notifications.show.updateInstalled", group: "notifications", kind: SettingKind::Bool,
        label: "Update installed",
        description: Some("A new version was installed and is recording again."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "integrations.http", group: "integrations", kind: SettingKind::Bool,
        label: "HTTP to other hosts",
        description: Some("Lets http steps reach the hosts under \"Websites rules can call\": your home network or the internet. Steps to this PC (localhost) work without it. Internet hosts need https."),
        min: None, max: None, choices: &[], warning: Some("Turning this on ends BetterRecall's no-network guarantee while a host is allowed."), enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "integrations.webhooks", group: "integrations", kind: SettingKind::Bool,
        label: "Webhooks",
        description: Some("Lets webhook steps send signed JSON to this PC or to the hosts under \"Websites rules can call\". Internet hosts need https."),
        min: None, max: None, choices: &[], warning: Some("Turning this on ends BetterRecall's no-network guarantee while a host is allowed."), enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "gate.allowHosts", group: "integrations", kind: SettingKind::StringList,
        label: "Websites rules can call",
        description: Some("For steps that call a web address. localhost always works. Programs and scripts that a rule runs are not limited by this list."),
        min: None, max: None, choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "integrations.homeAssistant", group: "integrations", kind: SettingKind::Bool,
        label: "Home Assistant",
        description: Some("Lets home_assistant steps call services on your Home Assistant. The access token is kept encrypted by Windows, never in rules or exports."),
        min: None, max: None, choices: &[], warning: Some("Turning this on ends BetterRecall's no-network guarantee while an address is set."), enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "integrations.homeAssistantUrl", group: "integrations", kind: SettingKind::Text,
        label: "Home Assistant URL",
        description: Some("For example http://homeassistant.local:8123. Internet addresses need https."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("integrations.homeAssistant", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "integrations.localApi", group: "integrations", kind: SettingKind::Bool,
        label: "Localhost API",
        description: Some("Lets scripts and tools on this PC call BetterRecall over HTTP on 127.0.0.1, with an API token: status, search and Recall Gate. Needs Recall Gate on."),
        min: None, max: None, choices: &[], warning: Some("Any program on this PC that has the token can search your history and run rules that allow outside calls."), enabled_when: Some(("gate.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "integrations.localApiPort", group: "integrations", kind: SettingKind::Int,
        label: "Localhost API port",
        description: Some("0 picks a free port the first time the API starts. Otherwise 1024 to 65535."),
        min: Some(0.0), max: Some(65535.0), choices: &[], warning: None,
        enabled_when: Some(("integrations.localApi", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "storage.maxGb", group: "storage", kind: SettingKind::Int,
        label: "Maximum size (GB)",
        description: Some("Stored captures (database and keyframes). Above this, capture pauses, or the oldest captures are deleted when overwrite is on. Saved replays do not count and stay until you delete them."),
        min: Some(1.0), max: Some(20000.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "storage.minFreeGb", group: "storage", kind: SettingKind::Int,
        label: "Keep free on the data drive (GB)",
        description: Some("Below this, capture pauses, or the oldest captures are deleted when overwrite is on. 0 turns this off; capture then pauses only below 100 MB."),
        min: Some(0.0), max: Some(10000.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "storage.overwrite", group: "storage", kind: SettingKind::Bool,
        label: "Overwrite oldest",
        description: Some("Instead of pausing, delete the oldest captures until there is room: in each day the smallest changes first, window and app switches last."),
        min: None, max: None, choices: &[],
        warning: Some("Old captures are deleted automatically to make room. They cannot be recovered."),
        enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "retention.days", group: "storage", kind: SettingKind::Int,
        label: "Keep captures for (days)",
        description: Some("Saved replays stay until you delete them."),
        min: Some(1.0), max: Some(3650.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "retention.progressiveAfterDays", group: "storage", kind: SettingKind::Int,
        label: "Thin out captures older than (days)",
        description: Some("From this age, captures with the smallest change are deleted first, a little more each day. Window and app switches are kept. 0 turns thinning off."),
        min: Some(0.0), max: Some(3650.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "retention.progressiveOverDays", group: "storage", kind: SettingKind::Int,
        label: "Finish thinning after (more days)",
        description: Some("After that, only window and app switches are left, until the time limit deletes them."),
        min: Some(1.0), max: Some(3650.0), choices: &[], warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "log.level", group: "log", kind: SettingKind::Choice,
        label: "Log level",
        description: None,
        min: None, max: None, choices: CHOICES_LOG_LEVEL, warning: None, enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.enabled", group: "ai", kind: SettingKind::Bool,
        label: "AI Features",
        description: Some("Turns on AI Ask, AI Rule Assist and the Describe button for captures with an image."),
        min: None, max: None, choices: &[],
        warning: Some("With a cloud provider, turning this on ends BetterRecall's no-network guarantee: BetterRecall can then send your questions, captures and rules to the AI provider. Local AI keeps the guarantee, unless its model runs in the cloud."),
        enabled_when: None, needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.askEnabled", group: "ai", kind: SettingKind::Bool,
        label: "AI Ask",
        description: Some("Ask questions about your captures with the AI provider set up below."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.ruleAssist", group: "ai", kind: SettingKind::Bool,
        label: "AI Rule Assist",
        description: Some("Lets the AI provider write or change Recall Gate rules in the editor. Nothing is saved until you review the change and press Save."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.provider", group: "ai", kind: SettingKind::Choice,
        label: "Provider",
        description: Some("Which AI provider Describe, AI Ask and AI Rule Assist send to."),
        min: None, max: None, choices: CHOICES_AI_PROVIDER, warning: None,
        enabled_when: Some(("ai.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.model", group: "ai", kind: SettingKind::Text,
        label: "Model",
        description: Some("Model id. Empty uses the provider default (gemini-3.8-flash, gpt-6-luna, claude-opus-5-5). Local AI needs the name of a model your server has loaded."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.endpoint", group: "ai", kind: SettingKind::Text,
        label: "Endpoint",
        description: Some("Empty uses the official endpoint. Must start with https://, or http:// on localhost for a local server. Local AI only accepts this PC (127.0.0.1, ::1 or localhost); empty uses Ollama on port 11434. Other common ports: LM Studio 1234, llama.cpp 8080."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.localApi", group: "ai", kind: SettingKind::Choice,
        label: "Local server API",
        description: Some("Local AI only. Which API BetterRecall talks to on your local server. Check connection sets it from what answered."),
        min: None, max: None, choices: CHOICES_AI_LOCAL_API, warning: None,
        enabled_when: Some(("ai.provider", "local")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.localVision", group: "ai", kind: SettingKind::Bool,
        label: "Local model can read images",
        description: Some("Local AI only. Turn on when your local model accepts images, so Describe and AI Ask may send screenshots to it. Off sends text only."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ai.provider", "local")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.rulePlaceholders", group: "ai", kind: SettingKind::Bool,
        label: "Hide secrets in rules sent to Local AI",
        description: Some("AI Rule Assist replaces tokens, header values, web address details and match patterns with placeholders before sending. Cloud providers, and models that are not confirmed to run on this PC, always get placeholders."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ai.provider", "local")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.share", group: "ai", kind: SettingKind::Choice,
        label: "Capture details to share",
        description: Some("What a chat may send about a capture. Sensitive details are redacted; an image is sent only after on-screen text reading has checked it."),
        min: None, max: None, choices: CHOICES_AI_SHARE, warning: None,
        enabled_when: Some(("ai.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.chatMaxHits", group: "ai", kind: SettingKind::Int,
        label: "Captures per search",
        description: Some("Captures a chat may share for one search (1 to 20)."),
        min: Some(1.0), max: Some(20.0), choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.chatMaxImages", group: "ai", kind: SettingKind::Int,
        label: "Images per search",
        description: Some("Images a chat may share for one search (0 to 8)."),
        min: Some(0.0), max: Some(8.0), choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.dailyRequests", group: "ai", kind: SettingKind::Int,
        label: "Daily request limit",
        description: Some("0 means no limit; BetterRecall warns at 80% and stops at 100%."),
        min: Some(0.0), max: Some(100000.0), choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.dailyTokens", group: "ai", kind: SettingKind::Int,
        label: "Daily token limit",
        description: Some("0 means no limit; BetterRecall warns at 80% and stops at 100%."),
        min: Some(0.0), max: Some(1000000000.0), choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.fullImages", group: "ai", kind: SettingKind::Bool,
        label: "Larger images for the AI provider",
        description: Some("Send the stored screenshot, up to 2048 px, instead of a 768 px one. It may show more of the screen and costs more tokens; the daily token limit still applies. Redaction still applies."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")), needs_battery: false,
    },

    SettingDescriptor {
        key: "ai.chatHistory", group: "ai", kind: SettingKind::Bool,
        label: "Save chat history",
        description: Some("Keep chats in the encrypted store. Turning it off deletes saved chats."),
        min: None, max: None, choices: &[], warning: None,
        enabled_when: Some(("ai.enabled", "true")), needs_battery: false,
    },
];

pub fn find_descriptor(key: &str) -> Option<&'static SettingDescriptor> {
    ALL_SETTINGS
        .iter()
        .find(|d| d.key.eq_ignore_ascii_case(key))
}

pub const NSFW_MAIN_KEYS: [&str; 2] = ["privacy.nsfwFilter", "privacy.nsfwLevel"];

pub fn nsfw_row_shown(key: &str, s: &Settings) -> bool {
    use br_contracts::nsfw::{filter_model_wanted, head_possible};
    match key {
        "privacy.nsfwFilter" => !head_possible(s),
        "privacy.nsfwLevel" => head_possible(s),
        "privacy.nsfwThreshold" => {
            s.privacy.nsfw_filter && head_possible(s)
        }
        "privacy.nsfwPrecision" | "privacy.nsfwDevice" => filter_model_wanted(s),
        "privacy.nsfwGpuAdapter" => filter_model_wanted(s) && s.privacy.nsfw_device == "gpu",
        _ => true,
    }
}

pub fn shown_row(key: &'static str, s: &Settings) -> &'static str {
    let key = row_of(key);
    if nsfw_row_shown(key, s) {
        key
    } else if br_contracts::nsfw::head_possible(s) {
        "privacy.nsfwLevel"
    } else {
        "privacy.nsfwFilter"
    }
}

pub fn descriptors_in_group(group: &str) -> impl Iterator<Item = &'static SettingDescriptor> {
    ALL_SETTINGS.iter().filter(move |d| d.group == group)
}

pub const AMD_MODE_KEY: &str = "inference.amdMode";
pub const AMD_PACKAGES_KEY: &str = "inference.amdPackages";
const IMAGE_TOKENS_WARNING: &str = "Changing this changes what is stored for search by picture. Screens saved before keep the old detail until you index them again.";

pub fn has_amd_gpu(gpus: &[GpuInfo]) -> bool {
    gpus.iter()
        .any(|g| g.vendor.trim().eq_ignore_ascii_case("AMD"))
}

pub fn amd_setting_shown(amd_hardware: Option<bool>, on: bool) -> bool {
    on || amd_hardware != Some(false)
}

pub const AMD_PCI_VENDOR: u32 = 0x1002;

#[cfg(windows)]
pub fn pc_gpus() -> Vec<GpuInfo> {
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
            let len = d.Description.iter().position(|c| *c == 0).unwrap_or(d.Description.len());
            out.push(GpuInfo {
                name: String::from_utf16_lossy(&d.Description[..len]).trim().to_string(),
                vendor: if d.VendorId == AMD_PCI_VENDOR { "AMD".to_string() } else { format!("{:#06x}", d.VendorId) },
            });
        }
    }
    out
}

#[cfg(not(windows))]
pub fn pc_gpus() -> Vec<GpuInfo> {
    Vec::new()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcMonitor {
    pub index: i32,
    pub device: String,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl PcMonitor {
    pub fn label(&self, all: &[PcMonitor]) -> String {
        let size = format!("{} × {}", self.width, self.height);
        if self.left == 0 && self.top == 0 {
            return trf("Main monitor ({0})", &[&size]);
        }
        let main = all.iter().find(|m| m.left == 0 && m.top == 0);
        let (w, h) = main.map_or((0, 0), |m| (m.width, m.height));
        if self.left + self.width <= 0 {
            trf("Monitor on the left ({0})", &[&size])
        } else if w > 0 && self.left >= w {
            trf("Monitor on the right ({0})", &[&size])
        } else if self.top + self.height <= 0 {
            trf("Monitor above ({0})", &[&size])
        } else if h > 0 && self.top >= h {
            trf("Monitor below ({0})", &[&size])
        } else {
            trf("Monitor {0} ({1})", &[&self.index, &size])
        }
    }
}

// PRIVACY: the agent keeps a choice by the identity of the screen and the numbers can change, so the boxes show what it captures; the numbers of the setting only count until the agent has taken over a new choice.
pub fn monitors_on(attached: &[i32], setting: &[i32], agent: Option<&br_contracts::MonitorChoice>) -> Vec<i32> {
    let on = match agent.filter(|a| a.setting == setting) {
        Some(a) => a.captured.as_slice(),
        None if setting.is_empty() => attached,
        None => setting,
    };
    attached.iter().copied().filter(|i| on.contains(i)).collect()
}

// PRIVACY: an empty list means all monitors, also those of later. It is not written while an excluded monitor is away. A choice with the same numbers as the old one gets its last number twice, because the agent takes equal lists for the same choice.
pub fn toggle_monitor(
    attached: &[i32],
    on_now: &[i32],
    setting: &[i32],
    agent: Option<&br_contracts::MonitorChoice>,
    excluded_away: bool,
    index: i32,
    on: bool,
) -> Vec<i32> {
    let mut next: Vec<i32> = on_now.iter().copied().filter(|i| *i != index).collect();
    if on {
        next.push(index);
    }
    next.sort_unstable();
    next.dedup();
    if next.is_empty() {
        return setting.to_vec();
    }
    if !excluded_away && attached.iter().all(|i| next.contains(i)) {
        return Vec::new();
    }
    if next == setting || agent.is_some_and(|a| a.setting == next && a.captured != next) {
        next.extend(next.last().copied());
    }
    next
}

#[cfg(windows)]
pub fn pc_monitors() -> Vec<PcMonitor> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
    let text = |w: &[u16]| String::from_utf16_lossy(&w[..w.iter().position(|c| *c == 0).unwrap_or(w.len())]);
    let mut out: Vec<PcMonitor> = Vec::new();
    // SAFETY: CreateDXGIFactory1 has no pointer preconditions and returns a fresh DXGI factory.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return out;
    };
    let mut a = 0u32;
    // SAFETY: `factory` is a live IDXGIFactory1.
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(a) } {
        a += 1;
        // SAFETY: `adapter` is a live IDXGIAdapter1 returned by EnumAdapters1.
        if !unsafe { adapter.GetDesc1() }.is_ok_and(|d| d.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) == 0) {
            continue;
        }
        let mut o = 0u32;
        // SAFETY: `adapter` is a live IDXGIAdapter1.
        while let Ok(output) = unsafe { adapter.EnumOutputs(o) } {
            o += 1;
            // SAFETY: `output` is a live IDXGIOutput returned by EnumOutputs.
            let Ok(d) = (unsafe { output.GetDesc() }) else {
                continue;
            };
            let device = text(&d.DeviceName);
            if !d.AttachedToDesktop.as_bool() || out.iter().any(|m| m.device == device) {
                continue;
            }
            let r = d.DesktopCoordinates;
            out.push(PcMonitor {
                index: out.len() as i32,
                device,
                left: r.left,
                top: r.top,
                width: r.right - r.left,
                height: r.bottom - r.top,
            });
        }
    }
    out
}

#[cfg(not(windows))]
pub fn pc_monitors() -> Vec<PcMonitor> {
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

fn amd_mode_shown(s: &Settings) -> &'static str {
    match s.inference.amd_choice() {
        br_contracts::AmdMode::Auto => "auto",
        br_contracts::AmdMode::On => "on",
        br_contracts::AmdMode::Off => "off",
    }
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
        "capture.ignoreWallpaper" => s.capture.ignore_wallpaper = v,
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
        "privacy.nsfwText" => s.privacy.nsfw_text = v,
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
        "privacy.requireTextRecognition" => s.privacy.require_text_recognition = v,
        "ocr.enabled" => s.ocr.enabled = v,
        "inference.fake" => s.inference.fake = v,
        "inference.amdPackages" => s.inference.amd_packages = v,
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
        "ipc.workWhileLocked" => s.ipc.work_while_locked = v,
        "gate.enabled" => s.gate.enabled = v,
        "gate.allowOutsideTrigger" => s.gate.allow_outside_trigger = v,
        "gate.protectSystem" => s.gate.protect_system = v,
        "gate.screenshotsOut" => s.gate.screenshots_out = v,
        "gate.screenshotsOutConfirm" => s.gate.screenshots_out_confirm = v,
        "integrations.http" => s.integrations.http = v,
        "notifications.quietFullscreen" => s.notifications.quiet_fullscreen = v,
        "notifications.show.replaySaved" => {
            s.replay.notify = v;
            s.notifications.set_on("replaySaved", v);
        }
        k if k.starts_with("notifications.show.") => {
            s.notifications.set_on(&k["notifications.show.".len()..], v);
        }
        "integrations.webhooks" => s.integrations.webhooks = v,
        "integrations.homeAssistant" => s.integrations.home_assistant = v,
        "integrations.localApi" => s.integrations.local_api = v,
        "storage.overwrite" => s.storage.overwrite = v,
        "ui.searchAlwaysOnTop" => s.ui.search_always_on_top = v,
        "ui.homeLatest" => s.ui.home_latest = v,
        "ui.startMinimized" => s.ui.start_minimized = v,
        "ai.enabled" => s.ai.enabled = v,
        "ai.chatHistory" => s.ai.chat_history = v,
        "ai.askEnabled" => s.ai.ask_enabled = v,
        "ai.ruleAssist" => s.ai.rule_assist = v,
        "ai.localVision" => s.ai.local_vision = v,
        "ai.rulePlaceholders" => s.ai.rule_placeholders = v,
        "ai.fullImages" => s.ai.full_images = v,
        "mcp.fullImages" => s.mcp.full_images = v,
        k if k.starts_with("mcp.tools.") => {
            s.mcp.tools.insert(k["mcp.tools.".len()..].to_string(), v);
        }
        "update.auto" => s.update.auto = v,
        _ => {}
    }
}

pub fn get_int(s: &Settings, key: &str) -> i64 {
    match key {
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
        "integrations.localApiPort" => i64::from(s.integrations.local_api_port),
        _ => 0,
    }
}

pub fn set_int(s: &mut Settings, key: &str, v: i64) {
    match key {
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
        "integrations.localApiPort" => s.integrations.local_api_port = v as i32,
        _ => {}
    }
}

pub fn get_double(s: &Settings, key: &str) -> f64 {
    match key {
        "capture.intervalMs" => f64::from(s.capture.interval_ms) / 1000.0,
        "ipc.maxPauseS" => f64::from(s.ipc.max_pause_s) / 3600.0,
        "capture.dirtyMinPercent" => s.capture.dirty_min_percent,
        "privacy.nsfwThreshold" => s.privacy.nsfw_threshold,
        "index.weakMatchBelow" => s.index.weak_match_below,
        _ => 0.0,
    }
}

pub fn set_double(s: &mut Settings, key: &str, v: f64) {
    match key {
        "capture.intervalMs" => s.capture.interval_ms = (v * 1000.0).round() as i32,
        "ipc.maxPauseS" => s.ipc.max_pause_s = (v * 3600.0).round() as i32,
        "capture.dirtyMinPercent" => s.capture.dirty_min_percent = v,
        "privacy.nsfwThreshold" => s.privacy.nsfw_threshold = v,
        "index.weakMatchBelow" => s.index.weak_match_below = v,
        _ => {}
    }
}

pub fn get_string(s: &Settings, key: &str) -> String {
    match key {
        "ui.theme" => s.ui.theme.clone(),
        "ui.motion" => s.ui.motion.clone(),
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
        "privacy.nsfwLevel" if !s.privacy.nsfw_filter => "off".to_string(),
        "privacy.nsfwLevel" => s.privacy.nsfw_level.clone(),
        "privacy.nsfwPrecision" => s.privacy.nsfw_precision.clone(),
        "inference.embeddingModel" => s.inference.embedding_model.clone(),
        "inference.amdMode" => amd_mode_shown(s).to_string(),
        "inference.nerPrecision" => s.inference.ner_precision.clone(),
        "privacy.nsfwGpuAdapter" => s.privacy.nsfw_gpu_adapter.clone(),
        "inference.runtime" => engine_choice::runtime_pair_value(&s.inference.runtime, &s.inference.device),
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
        "ai.localApi" => s.ai.local_api.clone(),
        "ai.share" => s.ai.share.clone(),
        "integrations.homeAssistantUrl" => s.integrations.home_assistant_url.clone(),
        _ => String::new(),
    }
}

pub fn is_valid_home_assistant_url(v: &str) -> bool {
    let v = v.trim();
    if v.is_empty() {
        return true;
    }
    br_contracts::settings::valid_home_assistant_url(v)
}

pub fn set_string(s: &mut Settings, key: &str, v: String) {
    match key {
        "ui.theme" => s.ui.theme = v,
        "ui.motion" => s.ui.motion = v,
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
        "privacy.nsfwLevel" => {
            s.privacy.nsfw_filter = v != "off";
            if v != "off" {
                s.privacy.nsfw_level = v;
            }
        }
        "privacy.nsfwPrecision" => s.privacy.nsfw_precision = v,
        "inference.embeddingModel" => s.inference.embedding_model = v,
        "inference.amdMode" => {
            s.inference.amd_mode = v;
            s.inference.amd_experimental = false;
        }
        "inference.nerPrecision" => s.inference.ner_precision = v,
        "privacy.nsfwGpuAdapter" => s.privacy.nsfw_gpu_adapter = v,
        "inference.runtime" => {
            let (runtime, device) = engine_choice::split_runtime_pair(&v);
            if device.is_some() || s.inference.runtime != "auto" {
                s.inference.device = device.unwrap_or_else(|| "auto".to_string());
            }
            s.inference.runtime = runtime;
        }
        "ocr.engine" => s.ocr.engine = v,
        "ocr.languages" => s.ocr.languages = v,
        "ocr.device" => s.ocr.device = v,
        "ocr.model" => s.ocr.model = v,
        "ocr.precision" => s.ocr.precision = v,
        "inference.device" => {
            s.inference.device = v;
            if !br_contracts::settings::valid_runtime_pair(&s.inference) {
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
        "ai.localApi" => s.ai.local_api = v,
        "ai.share" => s.ai.share = v,
        "integrations.homeAssistantUrl" => s.integrations.home_assistant_url = v,
        _ => {}
    }
}

pub fn get_string_list(s: &Settings, key: &str) -> Vec<String> {
    match key {
        "privacy.denyProcesses" => s.privacy.deny_processes.clone(),
        "privacy.denyPathPrefixes" => s.privacy.deny_path_prefixes.clone(),
        "privacy.denyTitlePatterns" => s.privacy.deny_title_patterns.clone(),
        "ipc.allowClients" => s.ipc.allow_clients.clone(),
        "gate.writeFolders" => s.gate.write_folders.clone(),
        "gate.watchFolders" => s.gate.watch_folders.clone(),
        "gate.allowHosts" => s.gate.allow_hosts.clone(),
        _ => Vec::new(),
    }
}

pub fn set_string_list(s: &mut Settings, key: &str, v: Vec<String>) {
    match key {
        "privacy.denyProcesses" => s.privacy.deny_processes = v,
        "privacy.denyPathPrefixes" => s.privacy.deny_path_prefixes = v,
        "privacy.denyTitlePatterns" => s.privacy.deny_title_patterns = v,
        "ipc.allowClients" => s.ipc.allow_clients = v,
        "gate.writeFolders" => s.gate.write_folders = v,
        "gate.watchFolders" => s.gate.watch_folders = v,
        "gate.allowHosts" => s.gate.allow_hosts = v,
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

pub fn short_decimal(v: f64) -> String {
    let places = (0..2).find(|p| (v * 10f64.powi(*p) - (v * 10f64.powi(*p)).round()).abs() < 1e-6).unwrap_or(2);
    crate::i18n::decimal(v, places as usize)
}

pub fn format_setting_for_input(s: &Settings, d: &SettingDescriptor) -> String {
    match d.kind {
        SettingKind::Int => get_int(s, d.key).to_string(),
        SettingKind::Double => short_decimal(get_double(s, d.key)),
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

fn parse_decimal(text: &str) -> Option<f64> {
    if !text.contains('.') && text.matches(',').count() == 1 {
        text.replace(',', ".").parse::<f64>().ok()
    } else {
        text.parse::<f64>().ok()
    }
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
                    Ok(v) if d.key == "ai.dailyTokens" || i32::try_from(v).is_ok() => v as f64,
                    _ => return Some(d.inline_error()),
                }
            } else {
                get_int(s, d.key) as f64
            };
            let in_range = d.min.is_none_or(|lo| n >= lo) && d.max.is_none_or(|hi| n <= hi);
            let extra = if d.key == "ipc.defaultResults" {
                (n as i64) <= get_int(s, "ipc.maxResults")
            } else if d.key == "integrations.localApiPort" {
                n == 0.0 || n >= 1024.0
            } else {
                true
            };
            in_range && extra
        }
        SettingKind::Double => {
            let x = if let Some(raw) = raw_override {
                match parse_decimal(raw.trim()) {
                    Some(v) if v.is_finite() => v,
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
                "ocr.languages" => br_contracts::valid_ocr_languages(&v),
                "ipc.pipeName" => br_contracts::valid_pipe_name(&v),
                "ai.model" => v.is_empty() || br_contracts::valid_ai_model(&v),
                "ai.endpoint" => v.is_empty() || br_contracts::valid_ai_endpoint(&v),
                "integrations.homeAssistantUrl" => is_valid_home_assistant_url(&v),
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

    pub fn load_saved(&mut self, saved: Settings, sent: SettingsEditor) -> Vec<&'static str> {
        self.original = sent.working;
        self.pinned.retain(|k| !sent.pinned.contains(k));
        self.refresh(saved)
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

    pub fn forget_mode_edits(&mut self, only: Option<&str>) {
        for &key in br_contracts::performance::MODE_KEYS {
            let Some(d) = find_descriptor(key).filter(|_| only.is_none_or(|o| o == key)) else {
                continue;
            };
            copy_setting(&self.original, &mut self.working, d);
            self.raw_inputs.remove(key);
            self.errors.remove(key);
            self.pinned.retain(|k| *k != key);
            let saved = self.original.performance.custom.iter().any(|c| c == key);
            self.working.performance.custom.retain(|c| saved || c != key);
        }
    }

    pub fn forget_edit(&mut self, d: &'static SettingDescriptor) {
        copy_setting(&self.original, &mut self.working, d);
        self.raw_inputs.remove(d.key);
        self.errors.remove(d.key);
        self.pinned.retain(|k| *k != d.key);
    }

    pub fn refresh(&mut self, fresh: Settings) -> Vec<&'static str> {
        let pending = self.changed_keys();
        let ai_marks_pending = pending.contains(&"ai.model");
        let ocr_model_pending = self.original.ocr.model != self.working.ocr.model;
        let old_working = std::mem::replace(&mut self.working, fresh.clone());
        self.original = fresh;
        for key in &pending {
            if let Some(d) = find_descriptor(key) {
                copy_setting(&old_working, &mut self.working, d);
            }
        }
        if ai_marks_pending {
            self.working.ai.local_cloud_model = old_working.ai.local_cloud_model;
            self.working.ai.local_checked_model = old_working.ai.local_checked_model;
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

    pub fn set_ocr_engine(&mut self, engine: &'static str) {
        set_string(&mut self.working, "ocr.engine", engine.to_string());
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
                if let Ok(n) = trimmed.parse::<i64>()
                    && (key == "ai.dailyTokens" || i32::try_from(n).is_ok())
                {
                    set_int(&mut self.working, key, n);
                    self.raw_inputs.remove(key);
                } else {
                    self.raw_inputs.insert(key, text);
                }
            }
            SettingKind::Double => {
                if let Some(x) = parse_decimal(trimmed)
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

    pub fn set_monitors(&mut self, monitors: Vec<i32>) {
        set_int_list(&mut self.working, "capture.monitors", monitors);
        self.raw_inputs.remove("capture.monitors");
        self.revalidate_key("capture.monitors");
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
        let (old, new) = (&self.original.ai, &self.working.ai);
        if old.model == new.model
            && (&old.local_cloud_model, &old.local_checked_model) != (&new.local_cloud_model, &new.local_checked_model)
        {
            out.push("ai.model");
        }
        for d in ALL_SETTINGS {
            if d.kind == SettingKind::ReadOnlyBool
                || (NSFW_MAIN_KEYS.contains(&d.key) && !nsfw_row_shown(d.key, &self.working))
            {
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
        label: "Panic",
        description: "Locks your history and pauses capture. Your saved history is not deleted.",
    },
];

pub fn hotkey_from_keystroke(ks: &Keystroke) -> Option<String> {
    let m = &ks.modifiers;
    if !(m.control || m.alt || m.platform) {
        return None;
    }
    let mut modifiers = 0;
    for (held, bit) in [
        (m.control, Hotkey::MOD_CONTROL),
        (m.alt, Hotkey::MOD_ALT),
        (m.shift, Hotkey::MOD_SHIFT),
        (m.platform, Hotkey::MOD_WIN),
    ] {
        if held {
            modifiers |= bit;
        }
    }
    let virtual_key = Hotkey::key_code(&ks.key)?;
    Some(Hotkey { modifiers, virtual_key }.to_string())
}

pub fn shortcut_used_by(
    s: &Settings,
    action: &str,
    combo: &str,
    shown: impl Fn(&str) -> bool,
) -> Option<&'static ShortcutSpec> {
    if combo.is_empty() {
        return None;
    }
    SHORTCUT_SPECS.iter().find(|spec| {
        spec.action != action
            && shown(spec.action)
            && s.hotkeys.get(spec.action).eq_ignore_ascii_case(combo)
    })
}

fn size_text(bytes: i64, base: f64, smallest: usize) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes.max(0) as f64 / base.powi(smallest as i32);
    let mut unit = smallest;
    while (v * 10.0).round() >= base * 10.0 && unit < UNITS.len() - 1 {
        v /= base;
        unit += 1;
    }
    let tenths = (v * 10.0).round();
    let whole = smallest == 0 && tenths % 10.0 == 0.0;
    format!("{} {}", crate::i18n::decimal(tenths / 10.0, usize::from(!whole)), UNITS[unit])
}

pub fn size_in(bytes: u64, base: f64, power: i32, decimals: usize) -> String {
    let v = bytes as f64 / base.powi(power);
    crate::i18n::decimal(if decimals == 0 { v.ceil() } else { v }, decimals)
}

pub fn format_size(bytes: i64) -> String {
    size_text(bytes, 1024.0, 0)
}

pub fn format_decimal_size(bytes: i64) -> String {
    if (1..100_000).contains(&bytes) {
        return format!("{} KB", size_in(bytes as u64, 1000.0, 1, 0));
    }
    size_text(bytes, 1000.0, 2)
}

pub fn transfer_text(done: u64, total: u64, bytes_per_second: f64) -> String {
    let speed = trf("{0} MB/s", &[&crate::i18n::decimal(bytes_per_second.max(0.0) / 1e6, 1)]);
    let gb = total >= 999_950_000;
    let part = |bytes: u64| size_in(bytes, 1000.0, if gb { 3 } else { 2 }, 1);
    trf(if gb { "{0} of {1} GB, {2}" } else { "{0} of {1} MB, {2}" }, &[&part(done.min(total)), &part(total), &speed])
}

pub fn day_estimate_gb(bytes: u64) -> Option<String> {
    (bytes as f64 >= 0.1 * 1024f64.powi(3)).then(|| size_in(bytes, 1024.0, 3, 1))
}

pub fn day_estimate_text(bytes: u64) -> String {
    match day_estimate_gb(bytes) {
        Some(gb) => trf("Estimated capture storage: about {0} GB a day", &[&gb]),
        None => trf("Estimated capture storage: less than {0} GB a day", &[&crate::i18n::decimal(0.1, 1)]),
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
    fn monitor_boxes_follow_the_screen_and_not_the_number_sweep26_h8() {
        let _why = br_testwhy::why!("sweep 26 H8: after monitors got new numbers the boxes showed the wrong ones as captured; they show what the agent captures");
        let agent = br_contracts::MonitorChoice { setting: vec![0, 2], captured: vec![0, 1], excluded_away: true };
        assert_eq!(vec![0, 1], monitors_on(&[0, 1], &[0, 2], Some(&agent)));
        assert_eq!(vec![1], monitors_on(&[0, 1], &[1], Some(&agent)), "the agent has not taken over the new choice yet");
        assert_eq!(vec![0, 1], monitors_on(&[0, 1], &[], None));
    }

    #[test]
    fn an_unchecked_monitor_that_is_away_is_not_turned_on_again_sweep26_h8() {
        let _why = br_testwhy::why!("sweep 26 H8: with an unchecked monitor unplugged, checking all boxes left wrote an empty list, which means all monitors, so the unchecked one was captured when it came back; the list stays explicit while one is away");
        assert_eq!(vec![0, 1], toggle_monitor(&[0, 1], &[0], &[0], None, true, 1, true));
        assert_eq!(Vec::<i32>::new(), toggle_monitor(&[0, 1], &[0], &[0], None, false, 1, true), "nobody is away: all, also later ones");
        assert_eq!(vec![0, 1, 1], toggle_monitor(&[0, 1], &[0], &[0, 1], None, true, 1, true), "same numbers, other monitors: the agent has to see a new choice");
        assert_eq!(vec![0], toggle_monitor(&[0, 1], &[0], &[0], None, false, 0, false), "the last box stays, an empty list would mean all");
    }

    #[test]
    fn a_small_day_estimate_is_not_zero_u4() {
        let _why = br_testwhy::why!("U4: the Performance mode page said 'about 0.0 GB a day' for a small estimate; below 0.1 GB it says less than 0.1 GB, and the mode notes leave the number out");
        const MB: u64 = 1_048_576;
        for small in [0, 30 * MB, 102 * MB] {
            assert_eq!("Estimated capture storage: less than 0.1 GB a day", day_estimate_text(small));
            assert_eq!(None, day_estimate_gb(small));
        }
        assert_eq!("Estimated capture storage: about 0.1 GB a day", day_estimate_text(103 * MB));
        assert_eq!("Estimated capture storage: about 1.5 GB a day", day_estimate_text(1536 * MB));
    }

    #[test]
    fn recorder_needs_ctrl_alt_or_win() {
        let _why = br_testwhy::why!("documented: the shortcut recorder needs Ctrl, Alt or Win and refuses bare and Shift-only keys, and writes the canonical text (agents.md 3.10)");
        for (keys, combo) in [
            ("ctrl-alt-k", Some("Ctrl+Alt+K")),
            ("win-shift-f12", Some("Shift+Win+F12")),
            ("ctrl-=", Some("Ctrl+=")),
            ("alt-space", Some("Alt+Space")),
            ("ctrl-pagedown", Some("Ctrl+PageDown")),
            ("ctrl-enter", None),
            ("shift-k", None),
            ("k", None),
        ] {
            let got = hotkey_from_keystroke(&Keystroke::parse(keys).unwrap());
            assert_eq!(got.as_deref(), combo, "{keys}");
        }
    }

    #[test]
    fn edits_made_while_a_save_runs_stay_pending_d11() {
        let _why = br_testwhy::why!("D11 a setting changed while Save was running was thrown away under 'Settings saved.'; the reply keeps what differs from the values that were sent");
        let mut ed = SettingsEditor::new(Settings::default());
        let mic = ed.working.audio.mic;
        ed.set_bool("audio.mic", !mic);
        let sent = ed.clone();
        let quiet = ed.working.notifications.quiet_fullscreen;
        ed.set_bool("notifications.quietFullscreen", !quiet);
        ed.set_raw_text("ipc.maxResults", "abc".to_string());
        let saved = sent.working.clone();
        let mut pending = ed.load_saved(saved.clone(), sent);
        pending.sort_unstable();
        assert_eq!(pending, ["ipc.maxResults", "notifications.quietFullscreen"]);
        assert_eq!(ed.working.audio.mic, !mic);
        assert_eq!(ed.working.notifications.quiet_fullscreen, !quiet);

        let mut ed = SettingsEditor::new(Settings::default());
        ed.set_bool("audio.mic", !mic);
        let sent = ed.clone();
        ed.set_bool("audio.mic", mic);
        assert_eq!(ed.load_saved(saved.clone(), sent), ["audio.mic"], "switched back while saving");

        let mut ed = SettingsEditor::new(Settings::default());
        ed.set_bool("audio.mic", !mic);
        let sent = ed.clone();
        assert!(ed.load_saved(saved, sent).is_empty());
        assert!(ed.changed_keys().is_empty());
    }

    #[test]
    fn amd_ep_note_shows_the_driver_state_while_the_toggle_is_on() {
        let _why = br_testwhy::why!("documented: AgentStatus.amdEp driver states map to info/ready/warning/error notes only while the AMD packages are allowed (agents.md 3.3, 3.10)");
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
    fn amd_packages_wait_for_a_choice_by_hand_and_show_only_where_relevant() {
        let _why = br_testwhy::why!("documented: AMD is Automatic by default, the download of AMD packages is off until chosen by hand and needs AMD on; both rows show only when an AMD card is present or the choice was changed (agents.md 3.10)");
        let mode = find_descriptor(AMD_MODE_KEY).unwrap();
        let packages = find_descriptor(AMD_PACKAGES_KEY).unwrap();
        assert_eq!(("performance", "performance"), (mode.group, packages.group));
        let mut s = Settings::default();
        assert_eq!("auto", get_string(&s, AMD_MODE_KEY));
        assert!(!get_bool(&s, AMD_PACKAGES_KEY));
        assert!(!packages.is_enabled(&s));
        set_string(&mut s, AMD_MODE_KEY, "on".to_string());
        assert!(packages.is_enabled(&s));
        assert!(!get_bool(&s, AMD_PACKAGES_KEY), "on alone is no consent to a download");
        let gpu = |vendor: &str| GpuInfo {
            name: "Adapter".to_string(),
            vendor: vendor.to_string(),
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
        let _why = br_testwhy::why!("documented: inference.laptopMode defaults to npuElseCpu and validates against br_contracts::LAPTOP_MODES (agents.md 3.10)");
        let d = find_descriptor("inference.laptopMode").unwrap();
        assert_eq!("performance", d.group);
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
        let _why = br_testwhy::why!("documented: inference.imageTokens defaults to 0 (Automatic), offers 0/70/140/280, and rejects invalid counts (agents.md 3.10)");
        let d = find_descriptor("inference.imageTokens").unwrap();
        assert_eq!("performance", d.group);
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
        let _why = br_testwhy::why!("01faf27: setting a performance mode key back to its stored value left it unpinned; SettingsEditor must pin it in performance.custom");
        let mut s = Settings::default();
        s.performance.mode = "high".to_string();
        let stored = s.capture.interval_ms;
        let mut ed = SettingsEditor::new(s);
        ed.set_raw_text("capture.intervalMs", (stored / 1000).to_string());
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
        let _why = br_testwhy::why!("documented: inference.cpuThreads defaults to 0 (Auto), offers 0..=CPU_THREADS_MAX, and rejects values above 64 (agents.md 3.10)");
        let d = find_descriptor("inference.cpuThreads").unwrap();
        assert_eq!("performance", d.group);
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
        let _why = br_testwhy::why!("documented: every br_contracts::Settings key must be explicitly placed in the UI schema or listed in HIDDEN_KEYS (agents.md 3.10)");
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
    fn every_switch_shows_and_changes_its_setting() {
        let _why = br_testwhy::why!("0.8.0, 2027-01-02: the switch for explicit text was shown as off while the setting was on, because its key could not be read");
        for d in ALL_SETTINGS.iter().filter(|d| d.kind == SettingKind::Bool) {
            for on in [true, false] {
                let mut s = Settings::default();
                set_bool(&mut s, d.key, on);
                assert_eq!(s.get_bool(d.key), Some(on), "{}", d.key);
            }
        }
    }

    #[test]
    fn nsfw_rows_follow_the_level() {
        let _why = br_testwhy::why!("documented: legacy nsfwGrid/nsfwDetector are removed and nsfwPrecision/nsfwThreshold gating follows privacy.nsfwLevel (agents.md 3.10)");
        assert!(find_descriptor("privacy.nsfwGrid").is_none());
        assert!(find_descriptor("privacy.nsfwDetector").is_none());
        let mut s = Settings::default();
        let precision = find_descriptor("privacy.nsfwPrecision").unwrap();
        let threshold = find_descriptor("privacy.nsfwThreshold").unwrap();
        set_string(&mut s, "privacy.nsfwLevel", "strongest".to_string());
        assert!(precision.is_enabled(&s) && threshold.is_enabled(&s));
        set_string(&mut s, "privacy.nsfwLevel", "fast".to_string());
        assert!(!precision.is_enabled(&s) && threshold.is_enabled(&s));
        set_string(&mut s, "privacy.nsfwLevel", "balanced".to_string());
        assert!(precision.is_enabled(&s) && threshold.is_enabled(&s));
        set_string(&mut s, "privacy.nsfwLevel", "off".to_string());
        assert!(!precision.is_enabled(&s) && !threshold.is_enabled(&s));
        assert!(!s.privacy.nsfw_filter);
        assert_eq!("balanced", s.privacy.nsfw_level, "Off keeps the stored level");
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
        let _why = br_testwhy::why!("documented: inference.runtime row maps runtime:device pairs cleanly and Lite edition disables inference.embeddingModel (agents.md 3.10)");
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
        assert_eq!(Some("models"), sub_of_key("inference.embeddingModel"));
        let lite = Settings { inference: br_contracts::InferenceSettings { edition: "lite".into(), ..Default::default() }, ..Default::default() };
        assert!(!find_descriptor("inference.embeddingModel").unwrap().is_enabled(&lite));
    }

    #[test]
    fn whisper_row_only_in_full() {
        let _why = br_testwhy::why!("cde796e: Speech model row must live on Models (in Audio before 0.8.0) with WHISPER_MODELS choices and stay disabled in Lite edition");
        let d = find_descriptor("audio.whisperModel").unwrap();
        assert_eq!("models", d.group);
        let values: Vec<_> = d.choices.iter().map(|c| c.value).collect();
        assert_eq!(br_contracts::settings::WHISPER_MODELS.to_vec(), values);
        let mut s = Settings::default();
        assert!(d.is_enabled(&s));
        s.inference.edition = "lite".to_string();
        assert!(!d.is_enabled(&s));
    }

    #[test]
    fn keys_to_sync_skips_pending_and_focused() {
        let _why = br_testwhy::why!("I1f (4565f0d): SettingsLoaded push overwrote the field being typed in; keys_to_sync must skip focused and pending keys");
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
        let _why = br_testwhy::why!("I1f (4565f0d): keys_to_sync must still sync all keys when none are focused or pending after skipping focused edits");
        let all = ["ai.model", "ai.endpoint"];
        assert_eq!(all.to_vec(), keys_to_sync(&all, &[], None));
        assert!(keys_to_sync(&[], &["ai.model"], Some("ai.model")).is_empty());
    }

    #[test]
    fn mcp_options_open_in_settings_and_clients_on_the_mcp_page() {
        let _why = br_testwhy::why!("s03 verified 2026-12-21: MCP tools, approvals, full images and bypass live in Settings > MCP tools and approvals; the MCP page keeps clients and links there");
        use crate::args::Page;
        assert_eq!(resolve_route(Some("mcpTools")), SettingsRoute::Sub("mcpTools"));
        assert_eq!(page_of_route(SettingsRoute::Sub("mcpTools")), None);
        assert_eq!(page_of_route(resolve_route(Some("mcp.fullImages"))), None);
        assert_eq!(page_of_route(resolve_route(Some("mcpClients"))), Some((Page::Mcp, None)));
        assert_eq!(parse_page_route("settings/privacySecurity/mcpTools"), Some((Page::Settings, Some("mcpTools".to_string()))));
    }

    #[test]
    fn old_ways_into_diagnostic_and_feedback_still_arrive_d75() {
        let _why = br_testwhy::why!("D-75, verified behavior: the category Diagnostic & Feedback is gone, and its links, page names and searches still open the log controls, the guide and About; Benchmark opens the page that replaced it");
        use crate::args::Page;
        let logs = || Some((Page::Help, Some("feedback#logs-and-diagnostics".to_string())));
        let feedback = || Some((Page::Help, Some("feedback".to_string())));
        let performance = || Some((Page::Settings, Some("performance".to_string())));
        for (param, to) in [
            ("log", logs()), ("log.level", logs()), ("feedback", feedback()), ("diagnosticFeedback", feedback()),
            ("help", Some((Page::Help, None))), ("userGuide", Some((Page::Help, None))), ("about", Some((Page::About, None))),
            ("update", Some((Page::About, None))), 
        ] {
            assert_eq!(to, page_of_route(resolve_route(Some(param))), "{param}");
        }
        for (link, to) in [
            ("settings/diagnostic-feedback/log", logs()), ("settings/diagnostic-feedback/log/log.level", logs()), ("settings/diagnostic-feedback", feedback()),
            ("settings/diagnostic-feedback/bench", performance()), ("settings/inference-performance/bench", performance()),
            ("settings/inference-performance/governance", performance()), ("settings/inference-performance/inference", performance()),
            ("settings/diagnostic-feedback/about", Some((Page::About, None))), ("settings/about", Some((Page::About, None))),
            ("settings/diagnostic-feedback/help", Some((Page::Help, None))), ("settings/user-guide", Some((Page::Help, None))),
        ] {
            assert_eq!(to, parse_page_route(link), "{link}");
        }
        let place = br_wiki::target("feedback#logs-and-diagnostics").unwrap();
        assert_eq!("Logs and diagnostics", place.0.sections[place.1].heading);
        assert_eq!(1, resolve_route(Some("about")).crumbs().len());
        assert_eq!(2, resolve_route(Some("bench")).crumbs().len());
        assert_eq!("inferencePerformance", resolve_route(Some("bench")).category().id);
        assert_eq!("userGuide", resolve_route(Some("log.level")).category().id);
    }

    #[test]
    fn a_result_shows_the_same_state_as_its_card_u8() {
        let _why = br_testwhy::why!("U8 review 1: the search read the stored value, so Lite showed On for instant replay and audio, and Developer Mode showed On for the unlock although the history was open");
        let state = |key: &str, s: &Settings, dev: bool| {
            let d = ALL_SETTINGS.iter().find(|d| d.key == key).unwrap();
            state_text(SettingsRoute::Setting { sub: d.group, key: d.key }, s, |_| None, dev)
        };
        let mut lite = Settings::default();
        lite.inference.edition = "lite".into();
        lite.replay.enabled = true;
        lite.audio.system = true;
        for key in ["replay.enabled", "audio.system", "notifications.show.replaySaved", "notifications.show.replayFailed", "notifications.show.fallbackWhisper"] {
            assert_eq!(Some("Off"), state(key, &lite, false).as_deref(), "{key}");
        }
        assert_eq!(Some("On"), state("capture.enabled", &lite, false).as_deref());
        let full = Settings::default();
        assert_eq!(Some("On"), state("security.requireUnlock", &full, false).as_deref());
        assert_eq!(Some("Off"), state("security.requireUnlock", &full, true).as_deref());
        assert_eq!(None, state("security.unlockMethod", &full, true));
        let route = SettingsRoute::Setting { sub: "capture", key: "capture.enabled" };
        let mut mode = Settings::default();
        mode.capture.enabled = false;
        assert_eq!(Some("Off"), state_text(route, &full, |_| Some(mode.clone()), false).as_deref(), "the value the mode sets is in force");
    }

    #[test]
    fn a_hidden_filter_setting_does_not_show_the_level_as_its_value() {
        let _why = br_testwhy::why!("hand check 134: the search showed the filter level as the value of 'Graphics card for the image filter', because the row is hidden and the level stood in for it");
        let state = |key: &str, s: &Settings| {
            let d = ALL_SETTINGS.iter().find(|d| d.key == key).unwrap();
            state_text(SettingsRoute::Setting { sub: d.group, key: d.key }, s, |_| None, false)
        };
        let s = Settings::default();
        assert!(state("privacy.nsfwLevel", &s).is_some());
        for key in ["privacy.nsfwGpuAdapter", "privacy.nsfwDevice", "privacy.nsfwPrecision", "privacy.nsfwThreshold"] {
            if !nsfw_row_shown(key, &s) {
                assert_eq!(None, state(key, &s), "{key}");
            }
        }
        assert!(!nsfw_row_shown("privacy.nsfwGpuAdapter", &s));
    }

    #[test]
    fn a_pc_without_a_battery_never_reads_about_one() {
        let _why = br_testwhy::why!("0.8.0 Performance and Quality Limit: a PC without a battery shows and finds no battery settings and no Power trigger for new rules; before the agent answers, the PC counts as having one");
        let found = |q: &str| search_settings_in(q, usize::MAX, &|en| en).iter().map(|h| h.route).collect::<Vec<_>>();
        let hidden = ["governance.pauseOnBattery", "inference.laptopMode"];
        let route = |key: &str| resolve_route(Some(key));
        assert!(hidden.iter().all(|k| hit_of(route(k)).is_some()), "unknown counts as having a battery");
        assert!(crate::views::gate_editor::trigger_offered("power"));
        note_battery(false);
        assert_eq!(Vec::<SettingsRoute>::new(), found("battery"));
        assert_eq!(Vec::<SettingsRoute>::new(), found("laptop"));
        assert!(hidden.iter().all(|k| hit_of(route(k)).is_none()));
        assert!(!crate::views::gate_editor::trigger_offered("power"));
        note_battery(true);
        assert!(found("battery").contains(&route(hidden[0])), "a battery that appears brings them back");
    }

    #[test]
    fn the_old_name_performance_mode_still_finds_the_page() {
        let _why = br_testwhy::why!("0.8.0 Performance and Quality Limit: the page was called Performance mode, and people still type that");
        for (code, old) in [("en", "performance mode"), ("de", "Leistungsmodus"), ("fr", "mode de performance"), ("vi", "ch\u{1EBF} \u{0111}\u{1ED9} hi\u{1EC7}u n\u{0103}ng")] {
            let text = std::fs::read_to_string(format!("{}/locales/{code}.json", env!("CARGO_MANIFEST_DIR"))).expect("catalog");
            let names: HashMap<String, String> = serde_json::from_str(&text).expect("catalog");
            let names: &'static HashMap<String, String> = Box::leak(Box::new(names));
            let hits = search_settings_in(old, 1, &|en| names.get(en).map_or(en, String::as_str));
            assert_eq!(Some(SettingsRoute::Sub("performance")), hits.first().map(|h| h.route), "{code}");
        }
    }

    #[test]
    fn word_hits_come_in_a_useful_order_d77() {
        let _why = br_testwhy::why!("D-77: \"disk\" listed Preview cache first and Storage and retention last; the order is exact name, start of the name, in the name, page about it, description");
        let first = |q: &str| search_settings_in(q, 1, &|en| en).remove(0);
        assert_eq!(SettingsRoute::Sub("storage"), first("disk").route);
        assert_eq!(SettingsRoute::Sub("storage"), first("space").route);
        assert_eq!(SettingsRoute::Sub("privacy"), first("privacy").route);
        assert_eq!("Model", first("model").label);
        assert_eq!("Pause indexing on battery", first("battery").label);
        assert_eq!(SettingsRoute::Sub("performance"), first("slow").route);
        assert_eq!("Record sound in replays", first("sound").label, "a name ranks before a page about it");
        let replay = search_settings_in("replay", usize::MAX, &|en| en);
        let at = |f: &dyn Fn(&SettingsRoute) -> bool| replay.iter().position(|h| f(&h.route)).expect("hit");
        let page = at(&|r| *r == SettingsRoute::Sub("replay"));
        let switch = at(&|r| matches!(r, SettingsRoute::Setting { key, .. } if key.starts_with("notifications.")));
        assert!(page < switch, "notification switches rank behind the page");
        assert_eq!("Replay saved", first("replay saved").label, "but an exact name is first");
        for q in ["disk", "battery", "password", "model", "search"] {
            let hits = search_settings_in(q, usize::MAX, &|en| en);
            assert!(hits.is_sorted_by_key(|h| std::cmp::Reverse(h.score)), "{q}");
        }
        assert_eq!(WORD_IN_NAME, search_score("m\u{1EAD}t kh\u{1EA9}u", false, &["\u{1EA8}n m\u{1EAD}t kh\u{1EA9}u"], &[]), "several words inside a name");
        assert_eq!(IN_NAME, search_score("\u{5BB9}\u{91CF}", false, &["\u{7A7A}\u{304D}\u{5BB9}\u{91CF}"], &[]), "a script without spaces");
    }

    #[test]
    fn trouble_words_open_the_feedback_page_first_d76() {
        let _why = br_testwhy::why!("D-76, verified behavior: crash, bug, logs and the like give the page Diagnostics & feedback as the first page, below settings that have the word in their name");
        let en = |q: &str| search_settings_in(q, usize::MAX, &|en| en).into_iter().map(|h| h.route).collect::<Vec<_>>();
        for q in ["crash", "bug", "broken", "not working", "contact", "email", "feedback", "report"] {
            let hits = en(q);
            let first_page = hits.iter().find(|r| matches!(r, SettingsRoute::Sub(_)));
            assert_eq!(Some(&SettingsRoute::Sub("feedback")), first_page, "{q}");
            assert_eq!(1, hits.iter().filter(|r| **r == SettingsRoute::Sub("feedback")).count(), "{q}");
        }
        assert_eq!(SettingsRoute::Setting { sub: "log", key: "log.level" }, en("log")[0]);
        assert_eq!(Some(&SettingsRoute::Sub("log")), en("logs").first());
        assert!(!en("replay").contains(&SettingsRoute::Sub("feedback")));
    }

    #[test]
    fn every_category_and_sub_label_translated() {
        let _why = br_testwhy::why!("documented: all 9 non-English UI locale catalogs must translate every Settings category, subcategory and description (agents.md 3.12)");
        let same_word = ["Audio", "Benchmark", "Keyframes", "Notifications", "Recall Gate"];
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
    fn settings_editor_tracks_diffs_and_validation() {
        let _why = br_testwhy::why!("documented: SettingsEditor enforces setting validation bounds and cross-field ipc.defaultResults <= ipc.maxResults rule (agents.md 3.10)");
        let mut ed = SettingsEditor::new(Settings::default());
        assert!(ed.changed_keys().is_empty());

        ed.set_raw_text("capture.intervalMs", "0.1".to_string());
        assert!(!ed.validate_all_changed());
        assert!(ed.errors.contains_key("capture.intervalMs"));

        ed.set_raw_text("capture.intervalMs", "1.5".to_string());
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
        let _why = br_testwhy::why!("documented: ipc.allowPurge security gate requires both ipc.enabled and ipc.allowControl to be enabled (agents.md 3.10)");
        let mut s = Settings::default();
        let allow_purge = find_descriptor("ipc.allowPurge").unwrap();
        assert!(!allow_purge.is_enabled(&s));
        s.ipc.allow_control = true;
        assert!(!allow_purge.is_enabled(&s));
        s.ipc.enabled = true;
        assert!(allow_purge.is_enabled(&s));
    }

    #[test]
    fn sizes_pick_the_unit_after_rounding_f17() {
        let _why = br_testwhy::why!("F17: 999,999,999 bytes read 1000.0 MB, an empty store 0.0 MB and whole sizes got a .0; the unit is picked after rounding and store sizes keep 0 B, whole numbers and TB");
        const TIB: i64 = 1 << 40;
        for (bytes, want) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1536, "1.5 KB"),
            (20 << 30, "20 GB"),
            ((1 << 30) - 1, "1 GB"),
            (TIB + TIB / 2, "1.5 TB"),
        ] {
            assert_eq!(format_size(bytes), want);
        }
        assert_eq!(format_decimal_size(999_999_999), "1.0 GB");
        assert_eq!(format_decimal_size(1_500_000_000_000), "1.5 TB");
        assert_eq!(transfer_text(0, 999_999_999, 0.0), "0.0 of 1.0 GB, 0.0 MB/s");
    }

    #[test]
    fn models_decimal_size_and_headroom_match_winui() {
        let _why = br_testwhy::why!("646928f: small model downloads showed 0.0 MB; format_decimal_size must format <0.1 MB in KB and has_enough_space enforce download headroom");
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
    fn no_setting_mentions_paddle_ocr() {
        let _why = br_testwhy::why!("documented: PaddleOCR recognisers were removed; no setting label, description, warning or choice may mention PaddleOCR (agents.md 3.10)");
        for d in ALL_SETTINGS {
            assert!(!d.label.contains("PaddleOCR"), "{} label", d.key);
            if let Some(desc) = d.description {
                assert!(!desc.contains("PaddleOCR"), "{} description", d.key);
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
        let _why = br_testwhy::why!("documented: standalone inference.fake row was removed in favor of UAC-gated Developer Mode (agents.md 3.10)");
        assert!(find_descriptor("inference.fake").is_none());
        assert!(
            ALL_SETTINGS
                .iter()
                .all(|d| d.key != "inference.fake" && !d.label.contains("Fake inference"))
        );
    }

    #[test]
    fn int_overflow_is_refused_not_wrapped_s19_a04() {
        let _why = br_testwhy::why!("S19-A-04: 4294967297 in Keep history wrapped to 1 via `as i32` and saved; set_raw_text keeps out-of-i32 text raw so the range error shows");
        let mut ed = SettingsEditor::new(Settings::default());
        let before = get_int(&ed.working, "retention.days");
        ed.set_raw_text("retention.days", "4294967297".to_string());
        assert_eq!(get_int(&ed.working, "retention.days"), before);
        assert!(!ed.validate_all_changed());
        assert!(ed.errors.contains_key("retention.days"));
    }

    #[test]
    fn comma_decimal_is_accepted_s19_a14() {
        let _why = br_testwhy::why!("S19-A-14: decimal settings refused \"0,5\" typed with a comma decimal separator; parse_decimal maps a single comma to a dot");
        let mut ed = SettingsEditor::new(Settings::default());
        ed.set_raw_text("privacy.nsfwThreshold", "0,7".to_string());
        assert!((get_double(&ed.working, "privacy.nsfwThreshold") - 0.7).abs() < 1e-9);
        assert!(!ed.raw_inputs.contains_key("privacy.nsfwThreshold"));
        assert_eq!(parse_decimal("1,000.5"), None);
        assert_eq!(parse_decimal("1,2,3"), None);
    }

    #[test]
    fn decimal_box_uses_locale_separator_s19_t09() {
        let _why = br_testwhy::why!("S19-T-09: de-DE decimal boxes showed 12.50 while the UI used a comma; format_setting_for_input uses i18n::decimal and the comma form parses back");
        let mut s = Settings::default();
        s.capture.dirty_min_percent = 12.5;
        let d = find_descriptor("capture.dirtyMinPercent").unwrap();
        let shown = format_setting_for_input(&s, d);
        assert_eq!(shown, crate::i18n::decimal(12.5, 1));
        assert_eq!(parse_decimal(&shown.replace('.', ",")), Some(12.5));
    }

    #[test]
    fn hidden_replay_shortcut_does_not_block_s19_c06() {
        let _why = br_testwhy::why!("S19-C-06: Lite refused a combo as used by the hidden replay shortcut; shortcut_used_by skips specs the page does not show");
        let s = Settings::default();
        let combo = s.hotkeys.get("replay").to_string();
        assert!(!combo.is_empty());
        assert!(shortcut_used_by(&s, "search", &combo, |a| a != "replay").is_none());
        assert_eq!(shortcut_used_by(&s, "search", &combo, |_| true).map(|sp| sp.action), Some("replay"));
    }

    #[test]
    fn every_notification_has_a_switch_on_the_notifications_page() {
        let _why = br_testwhy::why!("s23 verified 2026-12-21: each catalog notification has a notifications.show.<id> switch on the Notifications page; turning it off adds the id to notifications.muted");
        for n in br_contracts::notifications::NOTIFICATIONS {
            let key = format!("notifications.show.{}", n.id);
            let d = find_descriptor(&key).unwrap_or_else(|| panic!("{} has no switch", n.id));
            assert_eq!("notifications", d.group);
            let mut s = Settings::default();
            assert!(get_bool(&s, d.key));
            set_bool(&mut s, d.key, false);
            assert_eq!(vec![n.id.to_string()], s.notifications.muted);
            assert!(!get_bool(&s, d.key));
            set_bool(&mut s, d.key, true);
            assert!(s.notifications.muted.is_empty());
        }
        let shown = descriptors_in_group("notifications").filter(|d| d.key.starts_with("notifications.show.")).count();
        assert_eq!(br_contracts::notifications::NOTIFICATIONS.len(), shown);
        assert!(get_bool(&Settings::default(), "notifications.quietFullscreen"));
    }

    #[test]
    fn replay_saved_has_one_switch_that_keeps_the_old_choice_l5() {
        let _why = br_testwhy::why!("L5: two switches on two pages had to be on for the Replay saved notification; one switch shows what is in effect, so a user who had turned off Notify after saving stays without it, and turning it on works at once");
        let key = "notifications.show.replaySaved";
        assert!(find_descriptor("replay.notify").is_none());
        let mut s = Settings::default();
        s.replay.notify = false;
        assert!(!get_bool(&s, key) && find_descriptor(key).unwrap().is_enabled(&s));
        set_bool(&mut s, key, true);
        assert!(s.replay.notify && get_bool(&s, key));
        s.notifications.set_on("replaySaved", false);
        assert!(!get_bool(&s, key));
    }

    #[test]
    fn automatic_runtime_keeps_the_device_of_the_other_page_l4() {
        let _why = br_testwhy::why!("L4: with Device set to CPU, choosing Automatic again under Runtime and device put Device back to Automatic without a word");
        let mut s = Settings::default();
        set_string(&mut s, "inference.device", "cpu".to_string());
        set_string(&mut s, "inference.runtime", "auto".to_string());
        assert_eq!("cpu", s.inference.device);
        set_string(&mut s, "inference.runtime", "openvino:gpu".to_string());
        set_string(&mut s, "inference.runtime", "auto".to_string());
        assert_eq!("auto", s.inference.device, "the device of the pair goes with it");
    }

    #[test]
    fn a_new_answer_about_the_same_model_can_be_saved_h2() {
        let _why = br_testwhy::why!("H2: when the local server says that the saved model runs elsewhere, Save must be offered, so the question about the guarantee is asked and the answer is kept");
        let mut e = SettingsEditor::new(Settings::default());
        assert!(e.changed_keys().is_empty());
        e.working.ai.local_cloud_model = "my-alias".to_string();
        assert_eq!(vec!["ai.model"], e.changed_keys());
        e.working.ai.model = "my-alias".to_string();
        assert_eq!(vec!["ai.model"], e.changed_keys());
    }

    #[test]
    fn a_refused_first_save_keeps_the_answer_about_the_model_h2() {
        let _why = br_testwhy::why!("H2 review: the save that waits for Windows Hello is refused first, and the refresh after it dropped the pending answer about where the model runs, so the second save saved nothing; the answer stays while the model or the answer is pending");
        let mut saved = Settings::default();
        saved.ai.provider = "local".to_string();
        saved.ai.model = "my-alias".to_string();
        for (cloud, checked) in [("my-alias", ""), ("", "my-alias http://127.0.0.1:11434")] {
            for model in ["my-alias", "other"] {
                let mut e = SettingsEditor::new(saved.clone());
                e.working.ai.model = model.to_string();
                e.working.ai.local_cloud_model = cloud.to_string();
                e.working.ai.local_checked_model = checked.to_string();
                let mut fresh = saved.clone();
                fresh.ui.theme = "dark".to_string();
                assert_eq!(vec!["ai.model"], e.refresh(fresh));
                let ai = &e.working.ai;
                assert_eq!((model, cloud, checked), (ai.model.as_str(), ai.local_cloud_model.as_str(), ai.local_checked_model.as_str()));
                assert_eq!(vec!["ai.model"], e.changed_keys());
            }
        }
        let mut e = SettingsEditor::new(saved.clone());
        let mut fresh = saved;
        fresh.ai.local_cloud_model = "my-alias".to_string();
        e.refresh(fresh);
        assert_eq!("my-alias", e.working.ai.local_cloud_model, "nothing pending: the saved answer counts");
    }

    #[test]
    fn search_hits_for_related_only_pages_use_parent_category() {
        let _why = br_testwhy::why!("s03 verified 2026-12-21: mcpClients and gateRules have no nav group; search showed raw id under Appearance & Behavior, now related label under parent category");
        let id = |e: &'static str| e;
        for (q, sub, label, parent) in [("Cursor", "mcpClients", "AI assistants (MCP)", "ipc"), ("import and export", "gateRules", "Recall Gate rules", "gate")] {
            let hit = search_settings_in(q, 50, &id)
                .into_iter()
                .find(|h| h.route == SettingsRoute::Sub(sub))
                .unwrap_or_else(|| panic!("{q}: no hit for {sub}"));
            assert_eq!(hit.label, label);
            assert_eq!(hit.path, category_of_sub(parent).unwrap().label);
            assert_eq!(SettingsRoute::Sub(sub).category().id, category_of_sub(parent).unwrap().id);
        }
    }

    #[test]
    fn guarded_keys_have_the_label_the_window_shows() {
        let _why = br_testwhy::why!("0.7.1 Optiplex: the privacy notification showed raw setting names; every guarded key needs a label, the same one as in the window");
        for key in br_contracts::guarded_keys() {
            let label = br_contracts::guarded_key_label(key).unwrap_or_else(|| panic!("no label for {key}"));
            if let Some(d) = find_descriptor(key) {
                assert_eq!(d.label, label, "{key}");
                continue;
            }
            let shown = match key {
                "security.osIntegrity" | "mcp.tools" | "notifications.muted" => {
                    group_label(sub_of_key(key).unwrap()) == label
                }
                "capture.consented" => HIDDEN_KEYS.contains(&key),
                "security.bypass" => include_str!("bypass.rs").contains(&format!("tr(\"{label}\")")),
                "ipc.readClients" | "ipc.readBlocked" => include_str!("program_access.rs").contains(&format!("\"{label}\"")),
                "mcp.fullImages" => include_str!("mcp.rs").contains(&format!("\"{label}\"")),
                "ai.localCloudModel" | "ai.localCheckedModel" => find_descriptor("ai.model").unwrap().label == label,
                "gate.outsideClients" => include_str!("settings/outside.rs").contains(&format!("\"{label}\"")),
                "developer.mode" => include_str!("about.rs").contains(&format!("\"{label}\"")),
                "update.auto" => include_str!("update_page.rs").contains(&format!("\"{label}\"")),
                "inference.edition" => include_str!("models_page.rs").contains(&format!("\"{label}: {{0}}\"")),
                _ => false,
            };
            assert!(shown, "{key}: the window does not show {label}");
        }
    }
}
