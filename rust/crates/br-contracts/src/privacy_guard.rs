// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Direction-aware privacy guard: identifies settings changes that lower privacy protection
//! and extracts/applies the guarded subset of [`Settings`] for `keys\settings-guard.json`.

use std::collections::{BTreeMap, HashSet};

use serde_json::{Value, json};

use crate::edition::Edition;
use crate::mcp_tools::{MCP_TOOLS, mcp_tool};
use crate::settings::{AiDefaults, AiShare, Settings};

pub const KEY_PROTECTION: &str = "security.keyProtection";
pub const UNLOCK_METHOD: &str = "security.unlockMethod";

pub const GUARDED_PRIVACY_KEYS: &[&str] = &[
    "security.excludeOwnWindows",
    "security.requireUnlock",
    "security.memoryIsolation",
    "security.lockOnSessionLock",
    "security.unlockTimeoutMin",
    "security.foregroundRelockMin",
    "security.backgroundRelockMin",
    KEY_PROTECTION,
    UNLOCK_METHOD,
    "security.osIntegrity",
    "privacy.denyProcesses",
    "privacy.denyPathPrefixes",
    "privacy.denyTitlePatterns",
    "privacy.honorDisplayAffinity",
    "privacy.pauseOnLock",
    "privacy.browserBadgeDetection",
    "privacy.nsfwFilter",
    "privacy.nsfwLevel",
    "privacy.nsfwPrecision",
    "privacy.redactPasswords",
    "privacy.redactCards",
    "privacy.redactIds",
    "privacy.redactBirthDates",
    "privacy.redactEmails",
    "privacy.redactPhones",
    "privacy.redactNames",
    "privacy.redactAddresses",
    "privacy.nsfwThreshold",
    "privacy.recordSite",
    "privacy.searchHistory",
    "privacy.panicPurgeMinutes",
    "capture.consented",
    "ocr.enabled",
    "inference.edition",
    "audio.system",
    "audio.mic",
    "replay.encryptExports",
    "ai.enabled",
    "ai.fullImages",
    "ai.share",
    "ai.bypassPermissions",
    "ai.endpoint",
    "ai.provider",
    "ai.localVision",
    "ai.rulePlaceholders",
    "ipc.enabled",
    "ipc.allowControl",
    "ipc.allowPurge",
    "ipc.allowThumbnails",
    "ipc.workWhileLocked",
    "ipc.allowClients",
    "gate.enabled",
    "integrations.http",
    "integrations.webhooks",
    "integrations.homeAssistant",
    "integrations.homeAssistantUrl",
    "integrations.localApi",
    "gate.allowOutsideTrigger",
    "gate.writeFolders",
    "gate.watchFolders",
    "gate.allowHosts",
    "gate.protectSystem",
    "gate.outsideClients",
    "gate.screenshotsOut",
    "gate.screenshotsOutConfirm",
    "mcp.enabled",
    "mcp.fullImages",
    "mcp.bypassPermissions",
    "mcp.tools",
    "log.level",
    "developer.mode",
    "update.auto",
    "notifications.muted",
];

pub fn guarded_key_label(key: &str) -> Option<&'static str> {
    Some(match key {
        "security.excludeOwnWindows" => "Hide BetterRecall windows from capture",
        "security.requireUnlock" => "Require unlock to view history",
        "security.memoryIsolation" => "Memory isolation",
        "security.lockOnSessionLock" => "Lock when the PC is locked",
        "security.unlockTimeoutMin" => "MCP and command line stay unlocked for (minutes)",
        "security.foregroundRelockMin" => "Relock while open after",
        "security.backgroundRelockMin" => "Relock after closing or minimizing",
        KEY_PROTECTION => "Key protection",
        UNLOCK_METHOD => "Unlock method",
        "security.osIntegrity" => "OS Integrity",
        "privacy.denyProcesses" => "Never capture these apps",
        "privacy.denyPathPrefixes" => "Never capture apps in these folders",
        "privacy.denyTitlePatterns" => "Never capture windows whose title contains",
        "privacy.honorDisplayAffinity" => "Respect apps that hide from capture",
        "privacy.pauseOnLock" => "Pause when the PC is locked",
        "privacy.browserBadgeDetection" => "Detect private browser windows",
        "privacy.nsfwFilter" => "Filter explicit images",
        "privacy.nsfwLevel" => "Filter strength",
        "privacy.nsfwPrecision" => "Image filter precision",
        "privacy.redactPasswords" => "Hide passwords",
        "privacy.redactCards" => "Hide card numbers",
        "privacy.redactIds" => "Hide IBANs and ID numbers",
        "privacy.redactBirthDates" => "Hide birth dates",
        "privacy.redactEmails" => "Hide email addresses",
        "privacy.redactPhones" => "Hide phone numbers",
        "privacy.redactNames" => "Hide people's names",
        "privacy.redactAddresses" => "Hide street addresses",
        "privacy.nsfwThreshold" => "Sensitivity of the search-vector check",
        "privacy.recordSite" => "Record the website",
        "privacy.searchHistory" => "Search history",
        "privacy.panicPurgeMinutes" => "Panic purge (minutes)",
        "capture.consented" => "Consent given",
        "ocr.enabled" => "Read text in screenshots",
        "inference.edition" => "Edition",
        "audio.system" => "Transcribe system audio",
        "audio.mic" => "Transcribe microphone",
        "replay.encryptExports" => "Encrypt saved replays",
        "ai.enabled" => "AI Features",
        "ai.fullImages" => "Full-size images",
        "ai.share" => "Capture details to share",
        "ai.bypassPermissions" => "Bypass Permissions",
        "ai.endpoint" => "Endpoint",
        "ai.provider" => "Provider",
        "ai.localVision" => "Local model can read images",
        "ai.rulePlaceholders" => "Hide secrets in rules sent to Local AI",
        "ipc.enabled" => "Allow scripts (IPC)",
        "ipc.allowControl" => "Allow pause and resume",
        "ipc.allowPurge" => "Allow deleting",
        "ipc.allowThumbnails" => "Allow previews",
        "ipc.workWhileLocked" => "Keep scripts, MCP and Recall Gate working while BetterRecall locks itself",
        "ipc.allowClients" => "Allowed programs",
        "gate.enabled" => "Recall Gate",
        "integrations.http" => "HTTP to other hosts",
        "integrations.webhooks" => "Webhooks",
        "integrations.homeAssistant" => "Home Assistant",
        "integrations.homeAssistantUrl" => "Home Assistant URL",
        "integrations.localApi" => "Localhost API",
        "gate.allowOutsideTrigger" => "Let other programs run rules",
        "gate.writeFolders" => "Folders rules can write to",
        "gate.watchFolders" => "Folders rules can watch",
        "gate.allowHosts" => "Websites rules can call",
        "gate.protectSystem" => "Block system changes",
        "gate.outsideClients" => "Allowed programs",
        "gate.screenshotsOut" => "Let rules send screenshots",
        "gate.screenshotsOutConfirm" => "Ask before each screenshot is sent",
        "mcp.enabled" => "Allow AI assistants (MCP)",
        "mcp.fullImages" => "Full-size images",
        "mcp.bypassPermissions" => "Bypass Permissions",
        "mcp.tools" => "MCP tools and approvals",
        "log.level" => "Log level",
        "developer.mode" => "Developer Mode",
        "update.auto" => "Install updates automatically",
        "notifications.muted" => "Notifications",
        _ => return None,
    })
}

pub fn guarded_key_names(keys: &[&str]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for &k in keys {
        let name = guarded_key_label(k).unwrap_or(k);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join(", ")
}

fn key_protection_rank(mode: &str) -> i32 {
    match mode {
        "passphrase" => 2,
        "auto" | "tpm" => 1,
        _ => 0,
    }
}

pub fn key_protection_weaker(old: &str, new: &str) -> bool {
    key_protection_rank(new) < key_protection_rank(old)
}

fn log_level_rank(level: &str) -> i32 {
    match level.to_ascii_lowercase().as_str() {
        "error" => 0,
        "warn" => 1,
        "info" => 2,
        "debug" => 3,
        "trace" => 4,
        _ => 0,
    }
}

fn any_removed(old: &[String], new: &[String]) -> bool {
    let new_set: HashSet<&str> = new.iter().map(String::as_str).collect();
    old.iter().any(|item| !new_set.contains(item.as_str()))
}

fn guarded_muted(muted: &[String]) -> Vec<String> {
    crate::notifications::GUARDED_IDS
        .iter()
        .filter(|id| muted.iter().any(|m| m == *id))
        .map(|id| id.to_string())
        .collect()
}

fn any_added(old: &[String], new: &[String]) -> bool {
    let old_set: HashSet<&str> = old.iter().map(String::as_str).collect();
    new.iter().any(|item| !old_set.contains(item.as_str()))
}

fn allow_clients_weakened(old: &[String], new: &[String]) -> bool {
    if old.is_empty() {
        return false;
    }
    if new.is_empty() {
        return true;
    }
    let old_set: HashSet<&str> = old.iter().map(String::as_str).collect();
    new.iter().any(|item| !old_set.contains(item.as_str()))
}

fn mcp_tools_weakened(old: &Settings, new: &Settings) -> bool {
    for def in MCP_TOOLS {
        if !old.mcp.tool_on(def.name) && new.mcp.tool_on(def.name) {
            return true;
        }
    }
    for (k, &v) in &new.mcp.tools {
        if v && mcp_tool(k).is_none() && !old.mcp.tools.get(k).copied().unwrap_or(false) {
            return true;
        }
    }
    false
}

// PRIVACY: every weakening transition here requires confirm-presence and is recorded in privacy.log.
pub fn weakened_keys(old: &Settings, new: &Settings) -> Vec<&'static str> {
    let mut out = Vec::new();

    if old.security.exclude_own_windows && !new.security.exclude_own_windows {
        out.push("security.excludeOwnWindows");
    }
    if old.security.require_unlock && !new.security.require_unlock {
        out.push("security.requireUnlock");
    }
    if old.security.memory_isolation && !new.security.memory_isolation {
        out.push("security.memoryIsolation");
    }
    if old.security.lock_on_session_lock && !new.security.lock_on_session_lock {
        out.push("security.lockOnSessionLock");
    }
    if new.security.unlock_timeout_min > old.security.unlock_timeout_min {
        out.push("security.unlockTimeoutMin");
    }
    if new.security.foreground_relock_min > old.security.foreground_relock_min {
        out.push("security.foregroundRelockMin");
    }
    if new.security.background_relock_min > old.security.background_relock_min {
        out.push("security.backgroundRelockMin");
    }
    if key_protection_weaker(&old.security.key_protection, &new.security.key_protection) {
        out.push(KEY_PROTECTION);
    }
    // PRIVACY: either method lets another person in who knows only that secret, so a switch asks in both directions.
    if old.security.unlock_method != new.security.unlock_method {
        out.push(UNLOCK_METHOD);
    }
    if old.security.os_integrity && !new.security.os_integrity {
        out.push("security.osIntegrity");
    }

    if any_removed(&old.privacy.deny_processes, &new.privacy.deny_processes) {
        out.push("privacy.denyProcesses");
    }
    if any_removed(&old.privacy.deny_path_prefixes, &new.privacy.deny_path_prefixes) {
        out.push("privacy.denyPathPrefixes");
    }
    if any_removed(&old.privacy.deny_title_patterns, &new.privacy.deny_title_patterns) {
        out.push("privacy.denyTitlePatterns");
    }
    if old.privacy.honor_display_affinity && !new.privacy.honor_display_affinity {
        out.push("privacy.honorDisplayAffinity");
    }
    if old.privacy.pause_on_lock && !new.privacy.pause_on_lock {
        out.push("privacy.pauseOnLock");
    }
    if old.privacy.browser_badge_detection && !new.privacy.browser_badge_detection {
        out.push("privacy.browserBadgeDetection");
    }
    if old.privacy.nsfw_filter && !new.privacy.nsfw_filter {
        out.push("privacy.nsfwFilter");
    }
    if crate::nsfw::level_rank(&new.privacy.nsfw_level)
        < crate::nsfw::level_rank(&old.privacy.nsfw_level)
    {
        out.push("privacy.nsfwLevel");
    }
    if new.privacy.nsfw_precision == "int8" && old.privacy.nsfw_precision != "int8" {
        out.push("privacy.nsfwPrecision");
    }
    if old.privacy.redact_passwords && !new.privacy.redact_passwords {
        out.push("privacy.redactPasswords");
    }
    if old.privacy.redact_cards && !new.privacy.redact_cards {
        out.push("privacy.redactCards");
    }
    if old.privacy.redact_ids && !new.privacy.redact_ids {
        out.push("privacy.redactIds");
    }
    if old.privacy.redact_birth_dates && !new.privacy.redact_birth_dates {
        out.push("privacy.redactBirthDates");
    }
    if old.privacy.redact_emails && !new.privacy.redact_emails {
        out.push("privacy.redactEmails");
    }
    if old.privacy.redact_phones && !new.privacy.redact_phones {
        out.push("privacy.redactPhones");
    }
    if old.privacy.redact_names && !new.privacy.redact_names {
        out.push("privacy.redactNames");
    }
    if old.privacy.redact_addresses && !new.privacy.redact_addresses {
        out.push("privacy.redactAddresses");
    }
    if new.privacy.nsfw_threshold > old.privacy.nsfw_threshold {
        out.push("privacy.nsfwThreshold");
    }
    if !old.privacy.record_site && new.privacy.record_site {
        out.push("privacy.recordSite");
    }
    if !old.privacy.search_history && new.privacy.search_history {
        out.push("privacy.searchHistory");
    }

    if new.privacy.panic_purge_minutes < old.privacy.panic_purge_minutes {
        out.push("privacy.panicPurgeMinutes");
    }
    if !old.capture.consented && new.capture.consented {
        out.push("capture.consented");
    }
    if old.ocr.enabled && !new.ocr.enabled {
        out.push("ocr.enabled");
    }
    if Edition::parse(&old.inference.edition) == Edition::Full
        && Edition::parse(&new.inference.edition) == Edition::Lite
    {
        out.push("inference.edition");
    }

    if !old.audio.system && new.audio.system {
        out.push("audio.system");
    }
    if !old.audio.mic && new.audio.mic {
        out.push("audio.mic");
    }

    if old.replay.encrypt_exports && !new.replay.encrypt_exports {
        out.push("replay.encryptExports");
    }

    if !old.ai.enabled && new.ai.enabled {
        out.push("ai.enabled");
    }
    if !old.ai.full_images && new.ai.full_images {
        out.push("ai.fullImages");
    }
    if AiShare::rank(Some(&new.ai.share)) > AiShare::rank(Some(&old.ai.share)) {
        out.push("ai.share");
    }
    if !old.ai.bypass_permissions && new.ai.bypass_permissions {
        out.push("ai.bypassPermissions");
    }
    if new.ai.enabled {
        if AiDefaults::effective_endpoint(&new.ai) != AiDefaults::effective_endpoint(&old.ai) {
            out.push("ai.endpoint");
        }
        if !new.ai.provider.eq_ignore_ascii_case(&old.ai.provider) {
            out.push("ai.provider");
        }
    }
    if !old.ai.local_vision && new.ai.local_vision {
        out.push("ai.localVision");
    }
    if old.ai.rule_placeholders && !new.ai.rule_placeholders {
        out.push("ai.rulePlaceholders");
    }

    if !old.ipc.enabled && new.ipc.enabled {
        out.push("ipc.enabled");
    }
    if !old.ipc.allow_control && new.ipc.allow_control {
        out.push("ipc.allowControl");
    }
    if !old.ipc.allow_purge && new.ipc.allow_purge {
        out.push("ipc.allowPurge");
    }
    if !old.ipc.allow_thumbnails && new.ipc.allow_thumbnails {
        out.push("ipc.allowThumbnails");
    }
    if !old.ipc.work_while_locked && new.ipc.work_while_locked {
        out.push("ipc.workWhileLocked");
    }
    if allow_clients_weakened(&old.ipc.allow_clients, &new.ipc.allow_clients) {
        out.push("ipc.allowClients");
    }

    if !old.gate.enabled && new.gate.enabled {
        out.push("gate.enabled");
    }
    if !old.gate.allow_outside_trigger && new.gate.allow_outside_trigger {
        out.push("gate.allowOutsideTrigger");
    }
    if any_added(&old.gate.write_folders, &new.gate.write_folders) {
        out.push("gate.writeFolders");
    }
    if any_added(&old.gate.watch_folders, &new.gate.watch_folders) {
        out.push("gate.watchFolders");
    }
    if any_added(&old.gate.allow_hosts, &new.gate.allow_hosts) {
        out.push("gate.allowHosts");
    }
    if old.gate.protect_system && !new.gate.protect_system {
        out.push("gate.protectSystem");
    }
    if any_added(&old.gate.outside_clients, &new.gate.outside_clients) {
        out.push("gate.outsideClients");
    }
    if !old.gate.screenshots_out && new.gate.screenshots_out {
        out.push("gate.screenshotsOut");
    }
    if old.gate.screenshots_out_confirm && !new.gate.screenshots_out_confirm {
        out.push("gate.screenshotsOutConfirm");
    }
    if !old.integrations.http && new.integrations.http {
        out.push("integrations.http");
    }
    if !old.integrations.webhooks && new.integrations.webhooks {
        out.push("integrations.webhooks");
    }
    if !old.integrations.home_assistant && new.integrations.home_assistant {
        out.push("integrations.homeAssistant");
    }
    if old.integrations.home_assistant_url.trim() != new.integrations.home_assistant_url.trim()
        && !new.integrations.home_assistant_url.trim().is_empty()
    {
        out.push("integrations.homeAssistantUrl");
    }
    if !old.integrations.local_api && new.integrations.local_api {
        out.push("integrations.localApi");
    }

    if !old.mcp.enabled && new.mcp.enabled {
        out.push("mcp.enabled");
    }
    if !old.mcp.full_images && new.mcp.full_images {
        out.push("mcp.fullImages");
    }
    if !old.mcp.bypass_permissions && new.mcp.bypass_permissions {
        out.push("mcp.bypassPermissions");
    }
    if mcp_tools_weakened(old, new) {
        out.push("mcp.tools");
    }

    if log_level_rank(&new.log.level) > log_level_rank(&old.log.level) {
        out.push("log.level");
    }

    if !old.developer.mode && new.developer.mode {
        out.push("developer.mode");
    }

    if old.update.auto && !new.update.auto {
        out.push("update.auto");
    }

    if any_added(
        &guarded_muted(&old.notifications.muted),
        &guarded_muted(&new.notifications.muted),
    ) {
        out.push("notifications.muted");
    }

    out
}

pub fn extract_guarded_values(s: &Settings) -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    map.insert("security.excludeOwnWindows".to_string(), json!(s.security.exclude_own_windows));
    map.insert("security.requireUnlock".to_string(), json!(s.security.require_unlock));
    map.insert("security.memoryIsolation".to_string(), json!(s.security.memory_isolation));
    map.insert("security.lockOnSessionLock".to_string(), json!(s.security.lock_on_session_lock));
    map.insert("security.unlockTimeoutMin".to_string(), json!(s.security.unlock_timeout_min));
    map.insert("security.foregroundRelockMin".to_string(), json!(s.security.foreground_relock_min));
    map.insert("security.backgroundRelockMin".to_string(), json!(s.security.background_relock_min));
    map.insert(KEY_PROTECTION.to_string(), json!(s.security.key_protection));
    map.insert(UNLOCK_METHOD.to_string(), json!(s.security.unlock_method));
    map.insert("security.osIntegrity".to_string(), json!(s.security.os_integrity));

    map.insert("privacy.denyProcesses".to_string(), json!(s.privacy.deny_processes));
    map.insert("privacy.denyPathPrefixes".to_string(), json!(s.privacy.deny_path_prefixes));
    map.insert("privacy.denyTitlePatterns".to_string(), json!(s.privacy.deny_title_patterns));
    map.insert("privacy.honorDisplayAffinity".to_string(), json!(s.privacy.honor_display_affinity));
    map.insert("privacy.pauseOnLock".to_string(), json!(s.privacy.pause_on_lock));
    map.insert("privacy.browserBadgeDetection".to_string(), json!(s.privacy.browser_badge_detection));
    map.insert("privacy.nsfwFilter".to_string(), json!(s.privacy.nsfw_filter));
    map.insert("privacy.nsfwLevel".to_string(), json!(s.privacy.nsfw_level));
    map.insert("privacy.nsfwPrecision".to_string(), json!(s.privacy.nsfw_precision));
    map.insert("privacy.redactPasswords".to_string(), json!(s.privacy.redact_passwords));
    map.insert("privacy.redactCards".to_string(), json!(s.privacy.redact_cards));
    map.insert("privacy.redactIds".to_string(), json!(s.privacy.redact_ids));
    map.insert("privacy.redactBirthDates".to_string(), json!(s.privacy.redact_birth_dates));
    map.insert("privacy.redactEmails".to_string(), json!(s.privacy.redact_emails));
    map.insert("privacy.redactPhones".to_string(), json!(s.privacy.redact_phones));
    map.insert("privacy.redactNames".to_string(), json!(s.privacy.redact_names));
    map.insert("privacy.redactAddresses".to_string(), json!(s.privacy.redact_addresses));
    map.insert("privacy.nsfwThreshold".to_string(), json!(s.privacy.nsfw_threshold));
    map.insert("privacy.recordSite".to_string(), json!(s.privacy.record_site));
    map.insert("privacy.searchHistory".to_string(), json!(s.privacy.search_history));
    map.insert("privacy.panicPurgeMinutes".to_string(), json!(s.privacy.panic_purge_minutes));

    map.insert("capture.consented".to_string(), json!(s.capture.consented));
    map.insert("ocr.enabled".to_string(), json!(s.ocr.enabled));
    map.insert("inference.edition".to_string(), json!(s.inference.edition));

    map.insert("audio.system".to_string(), json!(s.audio.system));
    map.insert("audio.mic".to_string(), json!(s.audio.mic));

    map.insert("replay.encryptExports".to_string(), json!(s.replay.encrypt_exports));

    map.insert("ai.enabled".to_string(), json!(s.ai.enabled));
    map.insert("ai.fullImages".to_string(), json!(s.ai.full_images));
    map.insert("ai.share".to_string(), json!(s.ai.share));
    map.insert("ai.bypassPermissions".to_string(), json!(s.ai.bypass_permissions));
    map.insert("ai.endpoint".to_string(), json!(s.ai.endpoint));
    map.insert("ai.provider".to_string(), json!(s.ai.provider));
    map.insert("ai.localVision".to_string(), json!(s.ai.local_vision));
    map.insert("ai.rulePlaceholders".to_string(), json!(s.ai.rule_placeholders));

    map.insert("ipc.enabled".to_string(), json!(s.ipc.enabled));
    map.insert("ipc.allowControl".to_string(), json!(s.ipc.allow_control));
    map.insert("ipc.allowPurge".to_string(), json!(s.ipc.allow_purge));
    map.insert("ipc.allowThumbnails".to_string(), json!(s.ipc.allow_thumbnails));
    map.insert("ipc.workWhileLocked".to_string(), json!(s.ipc.work_while_locked));
    map.insert("ipc.allowClients".to_string(), json!(s.ipc.allow_clients));

    map.insert("gate.enabled".to_string(), json!(s.gate.enabled));
    map.insert("integrations.http".to_string(), json!(s.integrations.http));
    map.insert("integrations.webhooks".to_string(), json!(s.integrations.webhooks));
    map.insert("integrations.homeAssistant".to_string(), json!(s.integrations.home_assistant));
    map.insert("integrations.homeAssistantUrl".to_string(), json!(s.integrations.home_assistant_url));
    map.insert("integrations.localApi".to_string(), json!(s.integrations.local_api));
    map.insert("gate.allowOutsideTrigger".to_string(), json!(s.gate.allow_outside_trigger));
    map.insert("gate.writeFolders".to_string(), json!(s.gate.write_folders));
    map.insert("gate.watchFolders".to_string(), json!(s.gate.watch_folders));
    map.insert("gate.allowHosts".to_string(), json!(s.gate.allow_hosts));
    map.insert("gate.protectSystem".to_string(), json!(s.gate.protect_system));
    map.insert("gate.outsideClients".to_string(), json!(s.gate.outside_clients));
    map.insert("gate.screenshotsOut".to_string(), json!(s.gate.screenshots_out));
    map.insert("gate.screenshotsOutConfirm".to_string(), json!(s.gate.screenshots_out_confirm));

    map.insert("mcp.enabled".to_string(), json!(s.mcp.enabled));
    map.insert("mcp.fullImages".to_string(), json!(s.mcp.full_images));
    map.insert("mcp.bypassPermissions".to_string(), json!(s.mcp.bypass_permissions));
    map.insert("mcp.tools".to_string(), json!(s.mcp.tools));

    map.insert("log.level".to_string(), json!(s.log.level));

    map.insert("developer.mode".to_string(), json!(s.developer.mode));
    map.insert("update.auto".to_string(), json!(s.update.auto));

    map.insert(
        "notifications.muted".to_string(),
        json!(guarded_muted(&s.notifications.muted)),
    );

    map
}

fn parse_string_vec(v: &Value) -> Option<Vec<String>> {
    let arr = v.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(item.as_str()?.to_string());
    }
    Some(out)
}

fn parse_tools_map(v: &Value) -> Option<BTreeMap<String, bool>> {
    let obj = v.as_object()?;
    let mut out = BTreeMap::new();
    for (k, val) in obj {
        out.insert(k.clone(), val.as_bool()?);
    }
    Some(out)
}

pub fn apply_guarded_key(target: &mut Settings, key: &str, value: &Value) -> bool {
    match key {
        "security.excludeOwnWindows" => {
            let Some(v) = value.as_bool() else { return false };
            target.security.exclude_own_windows = v;
        }
        "security.requireUnlock" => {
            let Some(v) = value.as_bool() else { return false };
            target.security.require_unlock = v;
        }
        "security.memoryIsolation" => {
            let Some(v) = value.as_bool() else { return false };
            target.security.memory_isolation = v;
        }
        "security.lockOnSessionLock" => {
            let Some(v) = value.as_bool() else { return false };
            target.security.lock_on_session_lock = v;
        }
        "security.unlockTimeoutMin" => {
            let Some(v) = value.as_i64().and_then(|n| i32::try_from(n).ok()) else {
                return false;
            };
            target.security.unlock_timeout_min = v;
        }
        "security.foregroundRelockMin" => {
            let Some(v) = value.as_i64().and_then(|n| i32::try_from(n).ok()) else {
                return false;
            };
            target.security.foreground_relock_min = v;
        }
        "security.backgroundRelockMin" => {
            let Some(v) = value.as_i64().and_then(|n| i32::try_from(n).ok()) else {
                return false;
            };
            target.security.background_relock_min = v;
        }
        KEY_PROTECTION => {
            let Some(v) = value.as_str() else { return false };
            target.security.key_protection = v.to_string();
        }
        UNLOCK_METHOD => {
            let Some(v) = value.as_str() else { return false };
            target.security.unlock_method = v.to_string();
        }
        "security.osIntegrity" => {
            let Some(v) = value.as_bool() else { return false };
            target.security.os_integrity = v;
        }
        "privacy.denyProcesses" => {
            let Some(v) = parse_string_vec(value) else { return false };
            target.privacy.deny_processes = v;
        }
        "privacy.denyPathPrefixes" => {
            let Some(v) = parse_string_vec(value) else { return false };
            target.privacy.deny_path_prefixes = v;
        }
        "privacy.denyTitlePatterns" => {
            let Some(v) = parse_string_vec(value) else { return false };
            target.privacy.deny_title_patterns = v;
        }
        "privacy.honorDisplayAffinity" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.honor_display_affinity = v;
        }
        "privacy.pauseOnLock" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.pause_on_lock = v;
        }
        "privacy.browserBadgeDetection" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.browser_badge_detection = v;
        }
        "privacy.nsfwFilter" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.nsfw_filter = v;
        }
        "privacy.nsfwLevel" => {
            let Some(v) = value.as_str() else { return false };
            target.privacy.nsfw_level = v.to_string();
        }
        "privacy.nsfwPrecision" => {
            let Some(v) = value.as_str() else { return false };
            target.privacy.nsfw_precision = v.to_string();
        }
        "privacy.redactPasswords" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.redact_passwords = v;
        }
        "privacy.redactCards" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.redact_cards = v;
        }
        "privacy.redactIds" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.redact_ids = v;
        }
        "privacy.redactBirthDates" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.redact_birth_dates = v;
        }
        "privacy.redactEmails" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.redact_emails = v;
        }
        "privacy.redactPhones" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.redact_phones = v;
        }
        "privacy.redactNames" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.redact_names = v;
        }
        "privacy.redactAddresses" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.redact_addresses = v;
        }
        "privacy.nsfwThreshold" => {
            let Some(v) = value.as_f64() else { return false };
            target.privacy.nsfw_threshold = v;
        }
        "privacy.recordSite" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.record_site = v;
        }
        "privacy.searchHistory" => {
            let Some(v) = value.as_bool() else { return false };
            target.privacy.search_history = v;
        }
        "audio.system" => {
            let Some(v) = value.as_bool() else { return false };
            target.audio.system = v;
        }
        "audio.mic" => {
            let Some(v) = value.as_bool() else { return false };
            target.audio.mic = v;
        }
        "replay.encryptExports" => {
            let Some(v) = value.as_bool() else { return false };
            target.replay.encrypt_exports = v;
        }
        "ai.enabled" => {
            let Some(v) = value.as_bool() else { return false };
            target.ai.enabled = v;
        }
        "ai.fullImages" => {
            let Some(v) = value.as_bool() else { return false };
            target.ai.full_images = v;
        }
        "ai.share" => {
            let Some(v) = value.as_str() else { return false };
            target.ai.share = v.to_string();
        }
        "ai.bypassPermissions" => {
            let Some(v) = value.as_bool() else { return false };
            target.ai.bypass_permissions = v;
        }
        "ai.endpoint" => {
            let Some(v) = value.as_str() else { return false };
            target.ai.endpoint = v.to_string();
        }
        "ai.provider" => {
            let Some(v) = value.as_str() else { return false };
            target.ai.provider = v.to_string();
        }
        "ai.localVision" => {
            let Some(v) = value.as_bool() else { return false };
            target.ai.local_vision = v;
        }
        "ai.rulePlaceholders" => {
            let Some(v) = value.as_bool() else { return false };
            target.ai.rule_placeholders = v;
        }
        "update.auto" => {
            let Some(v) = value.as_bool() else { return false };
            target.update.auto = v;
        }
        "ipc.enabled" => {
            let Some(v) = value.as_bool() else { return false };
            target.ipc.enabled = v;
        }
        "ipc.allowControl" => {
            let Some(v) = value.as_bool() else { return false };
            target.ipc.allow_control = v;
        }
        "ipc.allowPurge" => {
            let Some(v) = value.as_bool() else { return false };
            target.ipc.allow_purge = v;
        }
        "ipc.allowThumbnails" => {
            let Some(v) = value.as_bool() else { return false };
            target.ipc.allow_thumbnails = v;
        }
        "ipc.workWhileLocked" => {
            let Some(v) = value.as_bool() else { return false };
            target.ipc.work_while_locked = v;
        }
        "ipc.requireUnlocked" => {
            let Some(v) = value.as_bool() else { return false };
            target.ipc.work_while_locked = !v;
        }
        "ipc.allowClients" => {
            let Some(v) = parse_string_vec(value) else { return false };
            target.ipc.allow_clients = v;
        }
        "gate.enabled" => {
            let Some(v) = value.as_bool() else { return false };
            target.gate.enabled = v;
        }
        "integrations.http" => {
            let Some(v) = value.as_bool() else { return false };
            target.integrations.http = v;
        }
        "integrations.webhooks" => {
            let Some(v) = value.as_bool() else { return false };
            target.integrations.webhooks = v;
        }
        "integrations.homeAssistant" => {
            let Some(v) = value.as_bool() else { return false };
            target.integrations.home_assistant = v;
        }
        "privacy.panicPurgeMinutes" => {
            let Some(v) = value.as_i64().and_then(|n| i32::try_from(n).ok()) else {
                return false;
            };
            target.privacy.panic_purge_minutes = v;
        }
        "capture.consented" => {
            let Some(v) = value.as_bool() else { return false };
            target.capture.consented = v;
        }
        "ocr.enabled" => {
            let Some(v) = value.as_bool() else { return false };
            target.ocr.enabled = v;
        }
        "inference.edition" => {
            let Some(v) = value.as_str() else { return false };
            target.inference.edition = v.to_string();
        }
        "integrations.homeAssistantUrl" => {
            let Some(v) = value.as_str() else { return false };
            target.integrations.home_assistant_url = v.to_string();
        }
        "integrations.localApi" => {
            let Some(v) = value.as_bool() else { return false };
            target.integrations.local_api = v;
        }
        "gate.allowOutsideTrigger" => {
            let Some(v) = value.as_bool() else { return false };
            target.gate.allow_outside_trigger = v;
        }
        "gate.writeFolders" => {
            let Some(v) = parse_string_vec(value) else { return false };
            target.gate.write_folders = v;
        }
        "gate.watchFolders" => {
            let Some(v) = parse_string_vec(value) else { return false };
            target.gate.watch_folders = v;
        }
        "gate.allowHosts" => {
            let Some(v) = parse_string_vec(value) else { return false };
            target.gate.allow_hosts = v;
        }
        "gate.protectSystem" => {
            let Some(v) = value.as_bool() else { return false };
            target.gate.protect_system = v;
        }
        "gate.outsideClients" => {
            let Some(v) = parse_string_vec(value) else { return false };
            target.gate.outside_clients = v;
        }
        "gate.screenshotsOut" => {
            let Some(v) = value.as_bool() else { return false };
            target.gate.screenshots_out = v;
        }
        "gate.screenshotsOutConfirm" => {
            let Some(v) = value.as_bool() else { return false };
            target.gate.screenshots_out_confirm = v;
        }
        "mcp.enabled" => {
            let Some(v) = value.as_bool() else { return false };
            target.mcp.enabled = v;
        }
        "mcp.fullImages" => {
            let Some(v) = value.as_bool() else { return false };
            target.mcp.full_images = v;
        }
        "mcp.bypassPermissions" => {
            let Some(v) = value.as_bool() else { return false };
            target.mcp.bypass_permissions = v;
        }
        "mcp.tools" => {
            let Some(v) = parse_tools_map(value) else { return false };
            target.mcp.tools = v;
        }
        "log.level" => {
            let Some(v) = value.as_str() else { return false };
            target.log.level = v.to_string();
        }
        "developer.mode" => {
            let Some(v) = value.as_bool() else { return false };
            target.developer.mode = v;
        }
        "notifications.muted" => {
            let Some(v) = parse_string_vec(value) else { return false };
            let muted = &mut target.notifications.muted;
            muted.retain(|m| !crate::notifications::GUARDED_IDS.contains(&m.as_str()));
            for id in guarded_muted(&v) {
                muted.push(id);
            }
        }
        _ => return false,
    }
    true
}

pub fn restore_weakened_keys(
    guard_values: &BTreeMap<String, Value>,
    file: &mut Settings,
) -> Vec<&'static str> {
    restore_weakened_keys_trusting(guard_values, &[], file)
}

pub fn restore_weakened_keys_trusting(
    guard_values: &BTreeMap<String, Value>,
    trust_missing: &[&str],
    file: &mut Settings,
) -> Vec<&'static str> {
    let mut baseline = extract_guarded_values(&Settings::default());
    if !trust_missing.is_empty() {
        let file_values = extract_guarded_values(file);
        for &k in trust_missing {
            if !guard_values.contains_key(k)
                && let Some(v) = file_values.get(k)
            {
                baseline.insert(k.to_string(), v.clone());
            }
        }
    }
    baseline.extend(guard_values.iter().map(|(k, v)| (k.clone(), v.clone())));
    let mut guard_settings = file.clone();
    for (k, v) in &baseline {
        apply_guarded_key(&mut guard_settings, k, v);
    }
    let weakened = weakened_keys(&guard_settings, file);
    for &k in &weakened {
        if let Some(v) = baseline.get(k) {
            apply_guarded_key(file, k, v);
        }
    }
    weakened
}

#[cfg(test)]
mod tests {
    type Case = (&'static str, fn(&mut Settings), fn(&mut Settings));

    use super::*;

    fn s() -> Settings {
        Settings::default()
    }

    #[test]
    fn unchanged_settings_report_nothing() {
        let _why = br_testwhy::why!("PRIVACY tag (privacy_guard.rs): unchanged settings must report no weakened privacy keys (agents.md 3.5)");
        let a = s();
        assert!(weakened_keys(&a, &a).is_empty());
    }

    #[test]
    fn guarded_keys_list_matches_extract() {
        let _why = br_testwhy::why!("documented: extracted HMAC map must cover all 51 GUARDED_PRIVACY_KEYS with no omissions (agents.md 3.4, 3.5)");
        let vals = extract_guarded_values(&s());
        assert_eq!(vals.len(), GUARDED_PRIVACY_KEYS.len());
        for &k in GUARDED_PRIVACY_KEYS {
            assert!(vals.contains_key(k), "missing {k}");
        }
    }

    #[test]
    fn security_keys_both_directions() {
        let _why = br_testwhy::why!("PRIVACY tag (privacy_guard.rs): weakening any guarded security.* key must trigger presence check while strengthening does not (agents.md 3.10)");
        let base = s();

        let cases: Vec<Case> = vec![
            (
                "security.excludeOwnWindows",
                |x| x.security.exclude_own_windows = true,
                |x| x.security.exclude_own_windows = false,
            ),
            (
                "security.requireUnlock",
                |x| x.security.require_unlock = true,
                |x| x.security.require_unlock = false,
            ),
            (
                "security.memoryIsolation",
                |x| x.security.memory_isolation = true,
                |x| x.security.memory_isolation = false,
            ),
            (
                "security.lockOnSessionLock",
                |x| x.security.lock_on_session_lock = true,
                |x| x.security.lock_on_session_lock = false,
            ),
            (
                "security.unlockTimeoutMin",
                |x| x.security.unlock_timeout_min = 15,
                |x| x.security.unlock_timeout_min = 30,
            ),
            (
                "security.foregroundRelockMin",
                |x| x.security.foreground_relock_min = 15,
                |x| x.security.foreground_relock_min = 60,
            ),
            (
                "security.backgroundRelockMin",
                |x| x.security.background_relock_min = 0,
                |x| x.security.background_relock_min = 60,
            ),
        ];

        for (key, strong, weak) in cases {
            let mut a = base.clone();
            let mut b = base.clone();
            strong(&mut a);
            weak(&mut b);
            assert_eq!(weakened_keys(&a, &b), vec![key], "weakening {key}");
            assert!(weakened_keys(&b, &a).is_empty(), "strengthening {key}");
        }
    }

    #[test]
    fn privacy_bools_and_thresholds_both_directions() {
        let _why = br_testwhy::why!("PRIVACY tag (privacy_guard.rs): weakening any guarded privacy.* bool or threshold requires presence confirmation (agents.md 3.10)");
        let base = s();
        let cases: Vec<Case> = vec![
            ("privacy.honorDisplayAffinity", |x| x.privacy.honor_display_affinity = true, |x| x.privacy.honor_display_affinity = false),
            ("privacy.pauseOnLock", |x| x.privacy.pause_on_lock = true, |x| x.privacy.pause_on_lock = false),
            ("privacy.browserBadgeDetection", |x| x.privacy.browser_badge_detection = true, |x| x.privacy.browser_badge_detection = false),
            ("privacy.nsfwFilter", |x| x.privacy.nsfw_filter = true, |x| x.privacy.nsfw_filter = false),
            ("privacy.nsfwLevel", |x| x.privacy.nsfw_level = "strongest".to_string(), |x| x.privacy.nsfw_level = "fast".to_string()),
            ("privacy.nsfwPrecision", |x| x.privacy.nsfw_precision = "auto".to_string(), |x| x.privacy.nsfw_precision = "int8".to_string()),
            ("privacy.redactPasswords", |x| x.privacy.redact_passwords = true, |x| x.privacy.redact_passwords = false),
            ("privacy.redactCards", |x| x.privacy.redact_cards = true, |x| x.privacy.redact_cards = false),
            ("privacy.redactIds", |x| x.privacy.redact_ids = true, |x| x.privacy.redact_ids = false),
            ("privacy.redactBirthDates", |x| x.privacy.redact_birth_dates = true, |x| x.privacy.redact_birth_dates = false),
            ("privacy.redactEmails", |x| x.privacy.redact_emails = true, |x| x.privacy.redact_emails = false),
            ("privacy.redactPhones", |x| x.privacy.redact_phones = true, |x| x.privacy.redact_phones = false),
            ("privacy.redactNames", |x| x.privacy.redact_names = true, |x| x.privacy.redact_names = false),
            ("privacy.redactAddresses", |x| x.privacy.redact_addresses = true, |x| x.privacy.redact_addresses = false),
            ("privacy.nsfwThreshold", |x| x.privacy.nsfw_threshold = 0.5, |x| x.privacy.nsfw_threshold = 0.9),
            ("privacy.recordSite", |x| x.privacy.record_site = false, |x| x.privacy.record_site = true),
            ("privacy.searchHistory", |x| x.privacy.search_history = false, |x| x.privacy.search_history = true),
        ];

        for (key, strong, weak) in cases {
            let mut a = base.clone();
            let mut b = base.clone();
            strong(&mut a);
            weak(&mut b);
            assert_eq!(weakened_keys(&a, &b), vec![key], "weakening {key}");
            assert!(weakened_keys(&b, &a).is_empty(), "strengthening {key}");
        }
    }

    #[test]
    fn ocr_edition_consent_and_panic_purge_are_guarded() {
        let _why = br_testwhy::why!("s20 G7: turning text recognition off, Full to Lite, consent and a lower panic delete time were not guarded, so they could be changed without Hello or outside the app unnoticed; they are guarded keys now");
        let cases: Vec<Case> = vec![
            ("privacy.panicPurgeMinutes", |x| x.privacy.panic_purge_minutes = 10, |x| x.privacy.panic_purge_minutes = 0),
            ("capture.consented", |x| x.capture.consented = false, |x| x.capture.consented = true),
            ("ocr.enabled", |x| x.ocr.enabled = true, |x| x.ocr.enabled = false),
            ("inference.edition", |x| x.inference.edition = "full".into(), |x| x.inference.edition = "lite".into()),
        ];
        for (key, strong, weak) in cases {
            let mut a = s();
            let mut b = s();
            strong(&mut a);
            weak(&mut b);
            assert_eq!(weakened_keys(&a, &b), vec![key], "weakening {key}");
            assert!(weakened_keys(&b, &a).is_empty(), "strengthening {key}");
            let mut file = b.clone();
            assert_eq!(restore_weakened_keys(&extract_guarded_values(&a), &mut file), vec![key], "restore {key}");
            assert_eq!(extract_guarded_values(&file), extract_guarded_values(&a), "{key}");
        }
    }

    #[test]
    fn unlock_method_integrity_local_ai_and_updates_are_guarded_d3() {
        let _why = br_testwhy::why!("D-3: another unlock method, OS Integrity off, images to a local model, no placeholders in rule help and automatic updates off were changed without a check, also by an edit of settings.json; they are guarded keys now");
        let cases: Vec<Case> = vec![
            ("security.osIntegrity", |x| x.security.os_integrity = true, |x| x.security.os_integrity = false),
            ("ai.localVision", |x| x.ai.local_vision = false, |x| x.ai.local_vision = true),
            ("ai.rulePlaceholders", |x| x.ai.rule_placeholders = true, |x| x.ai.rule_placeholders = false),
            ("update.auto", |x| x.update.auto = true, |x| x.update.auto = false),
            ("security.unlockMethod", |x| x.security.unlock_method = "hello".into(), |x| x.security.unlock_method = "password".into()),
        ];
        for (key, strong, weak) in cases {
            let mut a = s();
            let mut b = s();
            strong(&mut a);
            weak(&mut b);
            assert_eq!(weakened_keys(&a, &b), vec![key], "weakening {key}");
            let back = if key == UNLOCK_METHOD { vec![key] } else { vec![] };
            assert_eq!(weakened_keys(&b, &a), back, "other direction {key}");
            let mut file = b.clone();
            assert_eq!(restore_weakened_keys(&extract_guarded_values(&a), &mut file), vec![key], "restore {key}");
            assert_eq!(extract_guarded_values(&file), extract_guarded_values(&a), "{key}");
        }
        let mut free = s();
        free.capture.interval_ms += 1000;
        free.replay.seconds += 15;
        free.ai.chat_history = !free.ai.chat_history;
        free.retention.days += 1;
        assert!(weakened_keys(&s(), &free).is_empty() && weakened_keys(&free, &s()).is_empty());
    }

    #[test]
    fn deny_lists_order_and_add_ok_removal_weakens() {
        let _why = br_testwhy::why!("PRIVACY tag (privacy_guard.rs): removing an entry from deny lists weakens privacy while adding or reordering does not (agents.md 3.5)");
        let mut a = s();
        a.privacy.deny_processes = vec!["a.exe".into(), "b.exe".into()];
        a.privacy.deny_path_prefixes = vec![r"C:\secret".into(), r"D:\vault".into()];
        a.privacy.deny_title_patterns = vec!["InPrivate".into(), "Incognito".into()];

        let mut reordered = a.clone();
        reordered.privacy.deny_processes = vec!["b.exe".into(), "a.exe".into(), "c.exe".into()];
        reordered.privacy.deny_path_prefixes = vec![r"D:\vault".into(), r"C:\secret".into(), r"E:\priv".into()];
        reordered.privacy.deny_title_patterns = vec!["Incognito".into(), "InPrivate".into(), "Private".into()];
        assert!(weakened_keys(&a, &reordered).is_empty());

        let mut b = a.clone();
        b.privacy.deny_processes = vec!["a.exe".into()];
        assert_eq!(weakened_keys(&a, &b), vec!["privacy.denyProcesses"]);

        let mut c = a.clone();
        c.privacy.deny_path_prefixes = vec![r"C:\secret".into()];
        assert_eq!(weakened_keys(&a, &c), vec!["privacy.denyPathPrefixes"]);

        let mut d = a.clone();
        d.privacy.deny_title_patterns = vec!["InPrivate".into()];
        assert_eq!(weakened_keys(&a, &d), vec!["privacy.denyTitlePatterns"]);
    }

    #[test]
    fn audio_and_replay_both_directions() {
        let _why = br_testwhy::why!("PRIVACY tag (privacy_guard.rs): enabling audio capture or disabling replay.encryptExports weakens privacy (agents.md 3.5, 3.10)");
        let base = s();
        let cases: Vec<Case> = vec![
            ("audio.system", |x| x.audio.system = false, |x| x.audio.system = true),
            ("audio.mic", |x| x.audio.mic = false, |x| x.audio.mic = true),
            ("replay.encryptExports", |x| x.replay.encrypt_exports = true, |x| x.replay.encrypt_exports = false),
        ];
        for (key, strong, weak) in cases {
            let mut a = base.clone();
            let mut b = base.clone();
            strong(&mut a);
            weak(&mut b);
            assert_eq!(weakened_keys(&a, &b), vec![key], "weakening {key}");
            assert!(weakened_keys(&b, &a).is_empty(), "strengthening {key}");
        }
    }

    #[test]
    fn ai_keys_both_directions() {
        let _why = br_testwhy::why!("PRIVACY tag (privacy_guard.rs): enabling cloud AI, fullImages, bypassPermissions or wider ai.share weakens privacy (agents.md 3.10)");
        let base = s();
        let cases: Vec<Case> = vec![
            ("ai.enabled", |x| x.ai.enabled = false, |x| x.ai.enabled = true),
            ("ai.fullImages", |x| x.ai.full_images = false, |x| x.ai.full_images = true),
            ("ai.bypassPermissions", |x| x.ai.bypass_permissions = false, |x| x.ai.bypass_permissions = true),
            ("ai.share", |x| x.ai.share = AiShare::METADATA.into(), |x| x.ai.share = AiShare::TEXT.into()),
            ("ai.share", |x| x.ai.share = AiShare::TEXT.into(), |x| x.ai.share = AiShare::TEXT_IMAGES.into()),
            ("ai.share", |x| x.ai.share = AiShare::METADATA.into(), |x| x.ai.share = AiShare::TEXT_IMAGES.into()),
        ];
        for (key, strong, weak) in cases {
            let mut a = base.clone();
            let mut b = base.clone();
            strong(&mut a);
            weak(&mut b);
            assert_eq!(weakened_keys(&a, &b), vec![key], "weakening {key}");
            assert!(weakened_keys(&b, &a).is_empty(), "strengthening {key}");
        }
    }

    #[test]
    fn ai_endpoint_and_provider_weaken_only_while_ai_is_on() {
        let _why = br_testwhy::why!("F-3 (e37291d): ai.endpoint and ai.provider were unguarded; changing them while ai.enabled is true must require presence confirmation");
        let mut a = s();
        let mut b = s();
        b.ai.endpoint = "https://elsewhere.example/v1".into();
        assert!(weakened_keys(&a, &b).is_empty());

        a.ai.enabled = true;
        b.ai.enabled = true;
        assert_eq!(weakened_keys(&a, &b), vec!["ai.endpoint"]);
        assert_eq!(weakened_keys(&b, &a), vec!["ai.endpoint"]);

        let mut c = a.clone();
        c.ai.endpoint = format!("{}/", AiDefaults::effective_endpoint(&a.ai));
        assert!(weakened_keys(&a, &c).is_empty());

        let mut d = a.clone();
        d.ai.provider = AiDefaults::CLAUDE.into();
        assert_eq!(weakened_keys(&a, &d), vec!["ai.endpoint", "ai.provider"]);
    }

    #[test]
    fn restore_brings_back_background_relock_and_ai_endpoint() {
        let _why = br_testwhy::why!("F-3 (e37291d): security.backgroundRelockMin and ai.endpoint were unguarded; SettingsGuard restore must revert out-of-app weakenings");
        let mut guard = s();
        guard.ai.enabled = true;
        let vals = extract_guarded_values(&guard);
        let mut file = guard.clone();
        file.security.background_relock_min = 60;
        file.ai.endpoint = "https://elsewhere.example/v1".into();
        let restored = restore_weakened_keys(&vals, &mut file);
        assert_eq!(restored, vec!["security.backgroundRelockMin", "ai.endpoint"]);
        assert_eq!(file.security.background_relock_min, guard.security.background_relock_min);
        assert_eq!(file.ai.endpoint, guard.ai.endpoint);
    }

    #[test]
    fn key_missing_from_old_snapshot_compares_against_default() {
        let _why = br_testwhy::why!("S18-LB-07: guarded keys added in 0.6.0 (gate.*) missing from an older guard snapshot took the file value; a missing key now compares against Settings::default()");
        let mut vals = extract_guarded_values(&s());
        vals.remove("gate.protectSystem");
        let mut file = s();
        file.gate.protect_system = false;
        let restored = restore_weakened_keys(&vals, &mut file);
        assert_eq!(restored, vec!["gate.protectSystem"]);
        assert!(file.gate.protect_system);
    }

    #[test]
    fn ipc_keys_both_directions() {
        let _why = br_testwhy::why!("PRIVACY tag (privacy_guard.rs): broadening public IPC switches or allowClients weakens privacy and requires presence confirmation (agents.md 3.10)");
        let base = s();
        let cases: Vec<Case> = vec![
            ("ipc.enabled", |x| x.ipc.enabled = false, |x| x.ipc.enabled = true),
            ("ipc.allowControl", |x| x.ipc.allow_control = false, |x| x.ipc.allow_control = true),
            ("ipc.allowPurge", |x| x.ipc.allow_purge = false, |x| x.ipc.allow_purge = true),
            ("ipc.allowThumbnails", |x| x.ipc.allow_thumbnails = false, |x| x.ipc.allow_thumbnails = true),
            ("ipc.workWhileLocked", |x| x.ipc.work_while_locked = false, |x| x.ipc.work_while_locked = true),
        ];
        for (key, strong, weak) in cases {
            let mut a = base.clone();
            let mut b = base.clone();
            strong(&mut a);
            weak(&mut b);
            assert_eq!(weakened_keys(&a, &b), vec![key], "weakening {key}");
            assert!(weakened_keys(&b, &a).is_empty(), "strengthening {key}");
        }

        let mut empty = base.clone();
        empty.ipc.allow_clients = vec![];
        let mut one = base.clone();
        one.ipc.allow_clients = vec![r"C:\app\a.exe".into()];
        assert!(weakened_keys(&empty, &one).is_empty());
        assert_eq!(weakened_keys(&one, &empty), vec!["ipc.allowClients"]);
        let mut two = base.clone();
        two.ipc.allow_clients = vec![r"C:\app\a.exe".into(), r"C:\app\b.exe".into()];
        assert_eq!(weakened_keys(&one, &two), vec!["ipc.allowClients"]);
        assert!(weakened_keys(&two, &one).is_empty());
        let mut two_rev = base.clone();
        two_rev.ipc.allow_clients = vec![r"C:\app\b.exe".into(), r"C:\app\a.exe".into()];
        assert!(weakened_keys(&two, &two_rev).is_empty());
    }

    #[test]
    fn mcp_keys_and_tools_both_directions() {
        let _why = br_testwhy::why!("PRIVACY tag (privacy_guard.rs): enabling MCP, fullImages, bypassPermissions or any tool weakens privacy (agents.md 3.10)");
        let base = s();
        let cases: Vec<Case> = vec![
            ("mcp.enabled", |x| x.mcp.enabled = false, |x| x.mcp.enabled = true),
            ("mcp.fullImages", |x| x.mcp.full_images = false, |x| x.mcp.full_images = true),
            ("mcp.bypassPermissions", |x| x.mcp.bypass_permissions = false, |x| x.mcp.bypass_permissions = true),
        ];
        for (key, strong, weak) in cases {
            let mut a = base.clone();
            let mut b = base.clone();
            strong(&mut a);
            weak(&mut b);
            assert_eq!(weakened_keys(&a, &b), vec![key], "weakening {key}");
            assert!(weakened_keys(&b, &a).is_empty(), "strengthening {key}");
        }

        let a = base.clone();
        let mut b = base.clone();
        b.mcp.tools.insert("get_images".into(), true);
        assert_eq!(weakened_keys(&a, &b), vec!["mcp.tools"]);
        assert!(weakened_keys(&b, &a).is_empty());

        let mut off = base.clone();
        off.mcp.tools.insert("search_history".into(), false);
        assert!(weakened_keys(&a, &off).is_empty());
        assert_eq!(weakened_keys(&off, &a), vec!["mcp.tools"]);
    }

    #[test]
    fn log_level_both_directions() {
        let _why = br_testwhy::why!("PRIVACY tag (privacy_guard.rs): making log.level more verbose weakens privacy while raising severity does not (agents.md 3.10)");
        let levels = ["error", "warn", "info", "debug", "trace"];
        for i in 0..levels.len() {
            for j in 0..levels.len() {
                let mut a = s();
                let mut b = s();
                a.log.level = levels[i].into();
                b.log.level = levels[j].into();
                if j > i {
                    assert_eq!(
                        weakened_keys(&a, &b),
                        vec!["log.level"],
                        "{} -> {}",
                        levels[i],
                        levels[j]
                    );
                } else {
                    assert!(
                        weakened_keys(&a, &b).is_empty(),
                        "{} -> {}",
                        levels[i],
                        levels[j]
                    );
                }
            }
        }
    }

    #[test]
    fn developer_mode_both_directions() {
        let _why = br_testwhy::why!("PRIVACY tag (privacy_guard.rs): turning developer.mode on weakens privacy while turning it off does not (agents.md 3.10)");
        let off = s();
        let mut on = s();
        on.developer.mode = true;
        assert_eq!(weakened_keys(&off, &on), vec!["developer.mode"]);
        assert!(weakened_keys(&on, &off).is_empty());
        assert!(weakened_keys(&off, &off).is_empty());
        assert!(weakened_keys(&on, &on).is_empty());
    }

    #[test]
    fn nsfw_level_and_precision_guard_rules() {
        let _why = br_testwhy::why!("documented: lowering privacy.nsfwLevel from strongest or setting privacy.nsfwPrecision to int8 weakens privacy (agents.md 3.10)");
        let mut strongest = s();
        strongest.privacy.nsfw_level = "strongest".into();
        let mut fast = s();
        fast.privacy.nsfw_level = "fast".into();
        let mut balanced = s();
        balanced.privacy.nsfw_level = "balanced".into();

        assert_eq!(weakened_keys(&strongest, &fast), vec!["privacy.nsfwLevel"]);
        assert_eq!(weakened_keys(&strongest, &balanced), vec!["privacy.nsfwLevel"]);
        assert!(weakened_keys(&fast, &balanced).is_empty());
        assert!(weakened_keys(&balanced, &fast).is_empty());
        assert!(weakened_keys(&balanced, &strongest).is_empty());

        let auto_p = s();
        let mut int8_p = s();
        int8_p.privacy.nsfw_precision = "int8".into();
        let mut fp16_p = s();
        fp16_p.privacy.nsfw_precision = "fp16".into();

        assert_eq!(weakened_keys(&auto_p, &int8_p), vec!["privacy.nsfwPrecision"]);
        assert!(weakened_keys(&int8_p, &fp16_p).is_empty());
        assert!(weakened_keys(&auto_p, &fp16_p).is_empty());
    }

    #[test]
    fn muting_security_notifications_is_guarded_and_restored() {
        let _why = br_testwhy::why!("s23 verified 2026-12-21: adding privacy/developerMode/recallGate to notifications.muted weakens and is restored; other mutes stay unguarded and survive restore");
        let base = s();
        let mut other = s();
        other.notifications.muted = vec!["capturePaused".to_string()];
        assert!(weakened_keys(&base, &other).is_empty());
        for id in ["privacy", "developerMode", "recallGate"] {
            let mut m = other.clone();
            m.notifications.muted.push(id.to_string());
            assert_eq!(weakened_keys(&other, &m), vec!["notifications.muted"], "{id}");
            assert!(weakened_keys(&m, &other).is_empty(), "{id}");
        }
        let guard = extract_guarded_values(&base);
        let mut file = s();
        file.notifications.muted = vec!["capturePaused".to_string(), "privacy".to_string()];
        assert_eq!(restore_weakened_keys(&guard, &mut file), vec!["notifications.muted"]);
        assert_eq!(file.notifications.muted, vec!["capturePaused".to_string()]);
    }
}
