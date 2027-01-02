// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Direction-aware privacy guard: identifies settings changes that lower privacy protection
//! and extracts/applies the guarded subset of [`Settings`] for `keys\settings-guard.json`.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::bypass::BYPASS_KEY;
use crate::edition::Edition;
use crate::mcp_tools::{MCP_TOOLS, mcp_tool};
use crate::settings::{AiDefaults, AiShare, ReadClient, Settings};

pub const KEY_PROTECTION: &str = "security.keyProtection";
pub const UNLOCK_METHOD: &str = "security.unlockMethod";

pub const LOCAL_CHECKED_MODEL: &str = "ai.localCheckedModel";

struct Guarded {
    key: &'static str,
    get: fn(&Settings) -> Value,
    set: fn(&mut Settings, &Value) -> bool,
    weaker: fn(&Settings, &Settings) -> bool,
}

macro_rules! guarded {
    ($key:literal, $section:ident.$field:ident, whole $weaker:ident) => {
        Guarded {
            key: $key,
            get: |s| json!(s.$section.$field),
            set: |s, v| set_from(&mut s.$section.$field, v),
            weaker: $weaker,
        }
    };
    ($key:literal, $section:ident.$field:ident, $weaker:ident) => {
        Guarded {
            key: $key,
            get: |s| json!(s.$section.$field),
            set: |s, v| set_from(&mut s.$section.$field, v),
            weaker: |old, new| $weaker(&old.$section.$field, &new.$section.$field),
        }
    };
}

// PRIVACY: every weakening transition here requires confirm-presence and is recorded in privacy.log.
static GUARDED: &[Guarded] = &[
    guarded!("security.excludeOwnWindows", security.exclude_own_windows, off),
    guarded!("security.requireUnlock", security.require_unlock, off),
    guarded!("security.memoryIsolation", security.memory_isolation, off),
    guarded!("security.lockOnSessionLock", security.lock_on_session_lock, off),
    guarded!("security.unlockTimeoutMin", security.unlock_timeout_min, larger),
    guarded!("security.foregroundRelockMin", security.foreground_relock_min, larger),
    guarded!("security.backgroundRelockMin", security.background_relock_min, larger),
    guarded!("security.keyProtection", security.key_protection, key_protection_weaker),
    // PRIVACY: either method lets another person in who knows only that secret, so a switch asks in both directions.
    guarded!("security.unlockMethod", security.unlock_method, changed),
    guarded!("security.osIntegrity", security.os_integrity, off),
    // PRIVACY: this key has no trust at an upgrade: a value that was never signed counts as off.
    Guarded {
        key: BYPASS_KEY,
        get: |s| json!(s.security.bypass),
        set: |s, v| set_from(&mut s.security.bypass, v),
        weaker: |old, new| new.security.bypass.wider_than(&old.security.bypass),
    },
    guarded!("privacy.denyProcesses", privacy.deny_processes, removed),
    guarded!("privacy.denyPathPrefixes", privacy.deny_path_prefixes, removed),
    guarded!("privacy.denyTitlePatterns", privacy.deny_title_patterns, removed),
    guarded!("privacy.honorDisplayAffinity", privacy.honor_display_affinity, off),
    guarded!("privacy.pauseOnLock", privacy.pause_on_lock, off),
    guarded!("privacy.browserBadgeDetection", privacy.browser_badge_detection, off),
    guarded!("privacy.nsfwFilter", privacy.nsfw_filter, off),
    guarded!("privacy.nsfwLevel", privacy.nsfw_level, nsfw_level_lower),
    guarded!("privacy.nsfwText", privacy.nsfw_text, off),
    guarded!("privacy.nsfwPrecision", privacy.nsfw_precision, nsfw_precision_lower),
    guarded!("privacy.redactPasswords", privacy.redact_passwords, off),
    guarded!("privacy.redactCards", privacy.redact_cards, off),
    guarded!("privacy.redactIds", privacy.redact_ids, off),
    guarded!("privacy.redactBirthDates", privacy.redact_birth_dates, off),
    guarded!("privacy.redactEmails", privacy.redact_emails, off),
    guarded!("privacy.redactPhones", privacy.redact_phones, off),
    guarded!("privacy.redactNames", privacy.redact_names, off),
    guarded!("privacy.redactAddresses", privacy.redact_addresses, off),
    guarded!("privacy.requireTextRecognition", privacy.require_text_recognition, off),
    guarded!("privacy.nsfwThreshold", privacy.nsfw_threshold, larger),
    guarded!("privacy.recordSite", privacy.record_site, on),
    guarded!("privacy.searchHistory", privacy.search_history, on),
    guarded!("privacy.panicPurgeMinutes", privacy.panic_purge_minutes, smaller),
    guarded!("capture.consented", capture.consented, on),
    guarded!("ocr.enabled", ocr.enabled, off),
    guarded!("inference.edition", inference.edition, edition_lower),
    guarded!("audio.system", audio.system, on),
    guarded!("audio.mic", audio.mic, on),
    guarded!("replay.encryptExports", replay.encrypt_exports, off),
    guarded!("ai.enabled", ai.enabled, on),
    guarded!("ai.fullImages", ai.full_images, on),
    guarded!("ai.share", ai.share, share_wider),
    guarded!("ai.endpoint", ai.endpoint, whole ai_endpoint_changed),
    guarded!("ai.provider", ai.provider, whole ai_provider_changed),
    guarded!("ai.localVision", ai.local_vision, on),
    guarded!("ai.localCloudModel", ai.local_cloud_model, whole ai_cloud_mark_dropped),
    guarded!("ai.localCheckedModel", ai.local_checked_model, whole ai_checked_mark_added),
    guarded!("ai.rulePlaceholders", ai.rule_placeholders, off),
    guarded!("ipc.enabled", ipc.enabled, on),
    guarded!("ipc.allowControl", ipc.allow_control, on),
    guarded!("ipc.allowPurge", ipc.allow_purge, on),
    guarded!("ipc.allowThumbnails", ipc.allow_thumbnails, on),
    guarded!("ipc.workWhileLocked", ipc.work_while_locked, on),
    guarded!("ipc.allowClients", ipc.allow_clients, clients_wider),
    guarded!("ipc.readClients", ipc.read_clients, reader_added),
    guarded!("ipc.readBlocked", ipc.read_blocked, reader_unblocked),
    guarded!("gate.enabled", gate.enabled, on),
    guarded!("gate.allowOutsideTrigger", gate.allow_outside_trigger, on),
    guarded!("gate.writeFolders", gate.write_folders, added),
    guarded!("gate.watchFolders", gate.watch_folders, added),
    guarded!("gate.allowHosts", gate.allow_hosts, added),
    guarded!("gate.protectSystem", gate.protect_system, off),
    guarded!("gate.outsideClients", gate.outside_clients, added),
    guarded!("gate.screenshotsOut", gate.screenshots_out, on),
    guarded!("gate.screenshotsOutConfirm", gate.screenshots_out_confirm, off),
    guarded!("integrations.http", integrations.http, on),
    guarded!("integrations.webhooks", integrations.webhooks, on),
    guarded!("integrations.homeAssistant", integrations.home_assistant, on),
    guarded!("integrations.homeAssistantUrl", integrations.home_assistant_url, url_changed),
    guarded!("integrations.localApi", integrations.local_api, on),
    guarded!("mcp.enabled", mcp.enabled, on),
    guarded!("mcp.fullImages", mcp.full_images, on),
    guarded!("mcp.tools", mcp.tools, whole mcp_tools_weakened),
    guarded!("log.level", log.level, log_louder),
    guarded!("developer.mode", developer.mode, on),
    guarded!("update.auto", update.auto, off),
    Guarded {
        key: "notifications.muted",
        get: |s| json!(guarded_muted(&s.notifications.muted)),
        set: set_guarded_muted,
        weaker: |old, new| {
            added(
                &guarded_muted(&old.notifications.muted),
                &guarded_muted(&new.notifications.muted),
            )
        },
    },
];

pub fn guarded_keys() -> impl Iterator<Item = &'static str> {
    GUARDED.iter().map(|g| g.key)
}

pub fn guarded_key_label(key: &str) -> Option<&'static str> {
    Some(match key {
        "security.excludeOwnWindows" => "Hide BetterRecall windows from capture",
        "security.requireUnlock" => "Require unlock to view history",
        "security.memoryIsolation" => "Memory isolation",
        "security.lockOnSessionLock" => "Lock the history when Windows is locked",
        "security.unlockTimeoutMin" => "Lock scripts and AI apps after (minutes)",
        "security.foregroundRelockMin" => "Relock while open after",
        "security.backgroundRelockMin" => "Relock after closing or minimizing",
        KEY_PROTECTION => "Key protection",
        UNLOCK_METHOD => "Unlock method",
        "security.osIntegrity" => "OS Integrity",
        BYPASS_KEY => "Bypass permissions",
        "privacy.denyProcesses" => "Never capture these apps",
        "privacy.denyPathPrefixes" => "Never capture apps in these folders",
        "privacy.denyTitlePatterns" => "Never capture windows whose title contains",
        "privacy.honorDisplayAffinity" => "Respect apps that hide from capture",
        "privacy.pauseOnLock" => "Pause capture while Windows is locked",
        "privacy.browserBadgeDetection" => "Detect private browser windows",
        "privacy.nsfwFilter" => "Filter explicit images",
        "privacy.nsfwLevel" => "Filter explicit images",
        "privacy.nsfwText" => "Hide windows with explicit text",
        "privacy.nsfwPrecision" => "Image filter precision",
        "privacy.redactPasswords" => "Hide passwords",
        "privacy.redactCards" => "Hide card numbers",
        "privacy.redactIds" => "Hide IBANs and ID numbers",
        "privacy.redactBirthDates" => "Hide birth dates",
        "privacy.redactEmails" => "Hide email addresses",
        "privacy.redactPhones" => "Hide phone numbers",
        "privacy.redactNames" => "Hide people's names",
        "privacy.redactAddresses" => "Hide street addresses",
        "privacy.nsfwThreshold" => "Limit for explicit images",
        "privacy.recordSite" => "Record the website",
        "privacy.searchHistory" => "Search history",
        "privacy.panicPurgeMinutes" => "Delete on second Panic press (minutes)",
        "capture.consented" => "Consent given",
        "ocr.enabled" => "Read text in screenshots",
        "privacy.requireTextRecognition" => "Save only with text recognition",
        "inference.edition" => "Edition",
        "audio.system" => "Transcribe system audio",
        "audio.mic" => "Transcribe microphone",
        "replay.encryptExports" => "Encrypt saved replays",
        "ai.enabled" => "AI Features",
        "ai.fullImages" => "Larger images for the AI provider",
        "ai.share" => "Capture details to share",
        "ai.endpoint" => "Endpoint",
        "ai.provider" => "Provider",
        "ai.localVision" => "Local model can read images",
        "ai.localCloudModel" | LOCAL_CHECKED_MODEL => "Model",
        "ai.rulePlaceholders" => "Hide secrets in rules sent to Local AI",
        "ipc.enabled" => "Allow scripts (IPC)",
        "ipc.allowControl" => "Allow control",
        "ipc.allowPurge" => "Allow deleting",
        "ipc.allowThumbnails" => "Allow scripts to get screenshots",
        "ipc.workWhileLocked" => "Keep scripts, MCP and Recall Gate working while BetterRecall locks itself",
        "ipc.allowClients" => "Programs that may connect",
        "ipc.readClients" => "Programs that may read your history",
        "ipc.readBlocked" => "Blocked programs",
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
        "gate.outsideClients" => "Programs that may start rules",
        "gate.screenshotsOut" => "Let rules send screenshots",
        "gate.screenshotsOutConfirm" => "Ask before each screenshot is sent",
        "mcp.enabled" => "Allow AI assistants (MCP)",
        "mcp.fullImages" => "Larger images for AI apps",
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

fn set_from<T: DeserializeOwned>(target: &mut T, value: &Value) -> bool {
    T::deserialize(value).map(|v| *target = v).is_ok()
}

fn off(old: &bool, new: &bool) -> bool {
    *old && !*new
}

fn on(old: &bool, new: &bool) -> bool {
    !*old && *new
}

fn changed(old: &str, new: &str) -> bool {
    old != new
}

fn larger<T: PartialOrd>(old: &T, new: &T) -> bool {
    new > old
}

fn smaller<T: PartialOrd>(old: &T, new: &T) -> bool {
    new < old
}

fn removed(old: &[String], new: &[String]) -> bool {
    old.iter().any(|item| !new.contains(item))
}

fn added(old: &[String], new: &[String]) -> bool {
    removed(new, old)
}

// PRIVACY: an empty list lets every program connect, so the first entry narrows it. Reading is asked for apart from this.
fn clients_wider(old: &[String], new: &[String]) -> bool {
    !old.is_empty() && (new.is_empty() || added(old, new))
}

fn reader_added(old: &[ReadClient], new: &[ReadClient]) -> bool {
    new.iter().any(|c| !old.contains(c))
}

fn reader_unblocked(old: &[ReadClient], new: &[ReadClient]) -> bool {
    old.iter().any(|o| !new.iter().any(|n| n.key == o.key))
}

fn nsfw_level_lower(old: &str, new: &str) -> bool {
    crate::nsfw::level_rank(new) < crate::nsfw::level_rank(old)
}

fn nsfw_precision_lower(old: &str, new: &str) -> bool {
    new == "int8" && old != "int8"
}

fn edition_lower(old: &str, new: &str) -> bool {
    Edition::parse(old) == Edition::Full && Edition::parse(new) == Edition::Lite
}

fn share_wider(old: &str, new: &str) -> bool {
    AiShare::rank(Some(new)) > AiShare::rank(Some(old))
}

fn ai_endpoint_changed(old: &Settings, new: &Settings) -> bool {
    new.ai.enabled && AiDefaults::effective_endpoint(&new.ai) != AiDefaults::effective_endpoint(&old.ai)
}

fn ai_provider_changed(old: &Settings, new: &Settings) -> bool {
    new.ai.enabled && !new.ai.provider.eq_ignore_ascii_case(&old.ai.provider)
}

fn ai_checked_mark_added(old: &Settings, new: &Settings) -> bool {
    let mark = &new.ai.local_checked_model;
    *mark != old.ai.local_checked_model && !mark.is_empty() && !mark.starts_with('?')
}

fn ai_cloud_mark_dropped(old: &Settings, new: &Settings) -> bool {
    AiDefaults::is_local(&new.ai)
        && old.ai.model.trim() == new.ai.model.trim()
        && AiDefaults::effective_endpoint(&old.ai) == AiDefaults::effective_endpoint(&new.ai)
        && AiDefaults::leaves_pc(&old.ai)
        && !AiDefaults::leaves_pc(&new.ai)
}

fn url_changed(old: &str, new: &str) -> bool {
    old.trim() != new.trim() && !new.trim().is_empty()
}

fn log_louder(old: &str, new: &str) -> bool {
    log_level_rank(new) > log_level_rank(old)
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

fn guarded_muted(muted: &[String]) -> Vec<String> {
    crate::notifications::GUARDED_IDS
        .iter()
        .filter(|id| muted.iter().any(|m| m == *id))
        .map(|id| id.to_string())
        .collect()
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

fn set_guarded_muted(target: &mut Settings, value: &Value) -> bool {
    let mut ids = Vec::new();
    if !set_from(&mut ids, value) {
        return false;
    }
    let muted = &mut target.notifications.muted;
    muted.retain(|m| !crate::notifications::GUARDED_IDS.contains(&m.as_str()));
    muted.extend(guarded_muted(&ids));
    true
}

pub fn weakened_keys(old: &Settings, new: &Settings) -> Vec<&'static str> {
    GUARDED.iter().filter(|g| (g.weaker)(old, new)).map(|g| g.key).collect()
}

pub fn extract_guarded_values(s: &Settings) -> BTreeMap<String, Value> {
    GUARDED.iter().map(|g| (g.key.to_string(), (g.get)(s))).collect()
}

pub fn apply_guarded_key(target: &mut Settings, key: &str, value: &Value) -> bool {
    if key == "ipc.requireUnlocked" {
        return value.as_bool().map(|v| target.ipc.work_while_locked = !v).is_some();
    }
    GUARDED.iter().find(|g| g.key == key).is_some_and(|g| (g.set)(target, value))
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
        let _why = br_testwhy::why!("documented: extracted HMAC map must cover every key of the GUARDED table with no omissions (agents.md 3.4, 3.5)");
        let vals = extract_guarded_values(&s());
        assert_eq!(vals.len(), GUARDED.len());
        for g in GUARDED {
            assert!(vals.contains_key(g.key), "missing {}", g.key);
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
            ("privacy.nsfwText", |x| x.privacy.nsfw_text = true, |x| x.privacy.nsfw_text = false),
            ("privacy.nsfwPrecision", |x| x.privacy.nsfw_precision = "auto".to_string(), |x| x.privacy.nsfw_precision = "int8".to_string()),
            ("privacy.redactPasswords", |x| x.privacy.redact_passwords = true, |x| x.privacy.redact_passwords = false),
            ("privacy.redactCards", |x| x.privacy.redact_cards = true, |x| x.privacy.redact_cards = false),
            ("privacy.redactIds", |x| x.privacy.redact_ids = true, |x| x.privacy.redact_ids = false),
            ("privacy.redactBirthDates", |x| x.privacy.redact_birth_dates = true, |x| x.privacy.redact_birth_dates = false),
            ("privacy.redactEmails", |x| x.privacy.redact_emails = true, |x| x.privacy.redact_emails = false),
            ("privacy.redactPhones", |x| x.privacy.redact_phones = true, |x| x.privacy.redact_phones = false),
            ("privacy.redactNames", |x| x.privacy.redact_names = true, |x| x.privacy.redact_names = false),
            ("privacy.redactAddresses", |x| x.privacy.redact_addresses = true, |x| x.privacy.redact_addresses = false),
            ("privacy.requireTextRecognition", |x| x.privacy.require_text_recognition = true, |x| x.privacy.require_text_recognition = false),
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
    fn a_model_nobody_checked_does_not_count_as_local_h2() {
        let _why = br_testwhy::why!("H2 review: a saved local model that no server was asked about counted as running on this PC, so the guarantee said On and rule secrets went out readable; it stays unchecked until the server at this address lists it as its own");
        let mut a = s().ai;
        a.enabled = true;
        a.provider = AiDefaults::LOCAL.to_string();
        a.rule_placeholders = false;
        assert!(!AiDefaults::unchecked(&a), "no model, nothing is sent");
        a.model = "my-alias".to_string();
        assert!(AiDefaults::unchecked(&a) && AiDefaults::rule_placeholders(&a));
        a.local_checked_model = AiDefaults::checked_mark(" my-alias ", &format!("{}/", AiDefaults::effective_endpoint(&a)));
        assert!(!AiDefaults::unchecked(&a) && !AiDefaults::rule_placeholders(&a));
        let mut b = a.clone();
        b.model = "other".to_string();
        assert!(AiDefaults::unchecked(&b), "another model");
        b = a.clone();
        b.endpoint = "http://127.0.0.1:4000/v1".to_string();
        assert!(AiDefaults::unchecked(&b), "another server");
        b = a;
        b.local_cloud_model = "my-alias".to_string();
        assert!(AiDefaults::leaves_pc(&b) && !AiDefaults::unchecked(&b), "a cloud answer wins");
    }

    #[test]
    fn a_new_checked_mark_is_guarded_h2() {
        let _why = br_testwhy::why!("H2 review: an edited settings file could say that a cloud model was checked and runs on this PC, so the guarantee said On; a new mark is guarded, taking it away or an unconfirmed answer is not");
        let a = s();
        let endpoint = AiDefaults::effective_endpoint(&a.ai);
        let mut b = a.clone();
        b.ai.local_checked_model = AiDefaults::checked_mark("my-alias", &endpoint);
        assert_eq!(vec!["ai.localCheckedModel"], weakened_keys(&a, &b));
        assert!(weakened_keys(&b, &a).is_empty());
        let mut c = a.clone();
        c.ai.local_checked_model = AiDefaults::unconfirmed_mark("my-alias", &endpoint);
        assert!(weakened_keys(&a, &c).is_empty() && weakened_keys(&b, &c).is_empty());
        assert_eq!(vec!["ai.localCheckedModel"], weakened_keys(&c, &b));
    }

    #[test]
    fn a_model_the_server_runs_elsewhere_counts_as_leaving_h2() {
        let _why = br_testwhy::why!("H2: the answer of the local server that a model runs elsewhere was forgotten, so the guarantee stayed On and rule secrets went out readable; ai.localCloudModel keeps it for that model, and dropping it is guarded");
        let mut a = s();
        a.ai.enabled = true;
        a.ai.provider = AiDefaults::LOCAL.to_string();
        a.ai.model = "my-alias".to_string();
        a.ai.rule_placeholders = false;
        a.ai.local_checked_model = AiDefaults::checked_mark("my-alias", &AiDefaults::effective_endpoint(&a.ai));
        assert!(!AiDefaults::leaves_pc(&a.ai) && !AiDefaults::rule_placeholders(&a.ai));
        let here = a.clone();
        a.ai.local_cloud_model = "my-alias".to_string();
        assert!(AiDefaults::leaves_pc(&a.ai) && AiDefaults::rule_placeholders(&a.ai));
        assert_eq!(vec!["ai.localCloudModel"], weakened_keys(&a, &here));
        assert!(weakened_keys(&here, &a).is_empty());
        let mut other = a.clone();
        other.ai.model = "qwen3:8b".to_string();
        assert!(!AiDefaults::leaves_pc(&other.ai));
        other.ai.local_cloud_model.clear();
        assert!(weakened_keys(&a, &other).is_empty(), "another model needs no check for the old mark");
        other.ai.model = "gpt-oss:120b-cloud".to_string();
        assert!(AiDefaults::leaves_pc(&other.ai) && AiDefaults::rule_placeholders(&other.ai));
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
        let _why = br_testwhy::why!("PRIVACY tag (privacy_guard.rs): enabling cloud AI, fullImages or wider ai.share weakens privacy (agents.md 3.10)");
        let base = s();
        let cases: Vec<Case> = vec![
            ("ai.enabled", |x| x.ai.enabled = false, |x| x.ai.enabled = true),
            ("ai.fullImages", |x| x.ai.full_images = false, |x| x.ai.full_images = true),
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
        let _why = br_testwhy::why!("PRIVACY tag (privacy_guard.rs): enabling MCP, fullImages or any tool weakens privacy (agents.md 3.10)");
        let base = s();
        let cases: Vec<Case> = vec![
            ("mcp.enabled", |x| x.mcp.enabled = false, |x| x.mcp.enabled = true),
            ("mcp.fullImages", |x| x.mcp.full_images = false, |x| x.mcp.full_images = true),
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
        assert_eq!(weakened_keys(&balanced, &fast), vec!["privacy.nsfwLevel"]);
        assert!(weakened_keys(&fast, &balanced).is_empty());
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
    fn gate_and_integration_keys_both_directions() {
        let _why = br_testwhy::why!("J3 the weaker rules became one table, where a wrong rule for a gate or integrations key would weaken the tamper check unseen; every such key is checked both ways");
        let on = |k| (k, json!(false), json!(true));
        let off = |k| (k, json!(true), json!(false));
        let added = |k| (k, json!(["a"]), json!(["b", "a"]));
        for (key, strong, weak) in [
            on("gate.enabled"),
            on("gate.allowOutsideTrigger"),
            added("gate.writeFolders"),
            added("gate.watchFolders"),
            added("gate.allowHosts"),
            off("gate.protectSystem"),
            added("gate.outsideClients"),
            on("gate.screenshotsOut"),
            off("gate.screenshotsOutConfirm"),
            on("integrations.http"),
            on("integrations.webhooks"),
            on("integrations.homeAssistant"),
            ("integrations.homeAssistantUrl", json!(" http://a "), json!("http://b")),
            on("integrations.localApi"),
        ] {
            let (mut a, mut b) = (s(), s());
            assert!(apply_guarded_key(&mut a, key, &strong) && apply_guarded_key(&mut b, key, &weak));
            assert_eq!(weakened_keys(&a, &b), vec![key], "weakening {key}");
            if key != "integrations.homeAssistantUrl" {
                assert!(weakened_keys(&b, &a).is_empty(), "strengthening {key}");
            }
        }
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
