// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Deserializer, Serialize};

use crate::hotkey::Hotkey;
use crate::json::dotnet_float;
use crate::layout::PipeNames;
use crate::whisper_languages::WhisperLanguages;

fn deser_string_default_on_null<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

fn deser_or_default<'de, T, D>(d: D) -> Result<T, D::Error>
where
    T: Deserialize<'de> + Default,
    D: Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    #[serde(deserialize_with = "deser_or_default")]
    pub capture: CaptureSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub keyframes: KeyframeSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub replay: ReplaySettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub index: IndexSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub retention: RetentionSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub storage: StorageSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub audio: AudioSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub privacy: PrivacySettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub inference: InferenceSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub governance: GovernanceSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub security: SecuritySettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub hotkeys: HotkeySettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub ipc: IpcSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub mcp: McpSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub log: LogSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub ui: UiSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub ocr: OcrSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub ai: AiSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub update: UpdateSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub developer: DeveloperSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub performance: PerformanceSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub gate: GateSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub integrations: IntegrationsSettings,
    #[serde(deserialize_with = "deser_or_default")]
    pub notifications: crate::notifications::NotificationsSettings,
    #[serde(skip)]
    pub budget: crate::performance::PerfBudget,
}

impl Settings {
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        Some(match key {
            "capture.consented" => self.capture.consented,
            "capture.enabled" => self.capture.enabled,
            "capture.eventTriggers" => self.capture.event_triggers,
            "capture.pauseOnFullscreen" => self.capture.pause_on_fullscreen,
            "capture.ignoreWallpaper" => self.capture.ignore_wallpaper,
            "keyframes.enabled" => self.keyframes.enabled,
            "replay.enabled" => self.replay.enabled,
            "replay.audio" => self.replay.audio,
            "replay.duringFullscreen" => self.replay.during_fullscreen,
            "replay.encryptExports" => self.replay.encrypt_exports,
            "replay.notify" => self.replay.notify,
            "replay.searchable" => self.replay.searchable,
            "storage.overwrite" => self.storage.overwrite,
            "audio.system" => self.audio.system,
            "audio.mic" => self.audio.mic,
            "privacy.honorDisplayAffinity" => self.privacy.honor_display_affinity,
            "privacy.pauseOnLock" => self.privacy.pause_on_lock,
            "privacy.browserBadgeDetection" => self.privacy.browser_badge_detection,
            "privacy.nsfwFilter" => self.privacy.nsfw_filter,
            "privacy.nsfwText" => self.privacy.nsfw_text,
            "privacy.recordSite" => self.privacy.record_site,
            "privacy.searchHistory" => self.privacy.search_history,
            "privacy.redactPasswords" => self.privacy.redact_passwords,
            "privacy.redactCards" => self.privacy.redact_cards,
            "privacy.redactIds" => self.privacy.redact_ids,
            "privacy.redactBirthDates" => self.privacy.redact_birth_dates,
            "privacy.redactEmails" => self.privacy.redact_emails,
            "privacy.redactPhones" => self.privacy.redact_phones,
            "privacy.redactNames" => self.privacy.redact_names,
            "privacy.redactAddresses" => self.privacy.redact_addresses,
            "privacy.requireTextRecognition" => self.privacy.require_text_recognition,
            "inference.fake" => self.inference.fake,
            "inference.amdExperimental" => self.inference.amd_experimental,
            "inference.amdPackages" => self.inference.amd_packages,
            "developer.mode" => self.developer.mode,
            "governance.ecoQos" => self.governance.eco_qos,
            "governance.pauseOnBattery" => self.governance.pause_on_battery,
            "security.excludeOwnWindows" => self.security.exclude_own_windows,
            "security.requireUnlock" => self.security.require_unlock,
            "security.memoryIsolation" => self.security.memory_isolation,
            "security.lockOnSessionLock" => self.security.lock_on_session_lock,
            "security.osIntegrity" => self.security.os_integrity,
            "ipc.enabled" => self.ipc.enabled,
            "ipc.allowControl" => self.ipc.allow_control,
            "ipc.allowPurge" => self.ipc.allow_purge,
            "ipc.allowThumbnails" => self.ipc.allow_thumbnails,
            "ipc.workWhileLocked" => self.ipc.work_while_locked,
            "gate.enabled" => self.gate.enabled,
            "gate.allowOutsideTrigger" => self.gate.allow_outside_trigger,
            "gate.protectSystem" => self.gate.protect_system,
            "gate.screenshotsOut" => self.gate.screenshots_out,
            "gate.screenshotsOutConfirm" => self.gate.screenshots_out_confirm,
            "integrations.http" => self.integrations.http,
            "notifications.quietFullscreen" => self.notifications.quiet_fullscreen,
            "notifications.show.replaySaved" => self.replay.notify && self.notifications.id_on("replaySaved"),
            k if k.starts_with("notifications.show.") => self.notifications.id_on(&k["notifications.show.".len()..]),
            "integrations.webhooks" => self.integrations.webhooks,
            "integrations.homeAssistant" => self.integrations.home_assistant,
            "integrations.localApi" => self.integrations.local_api,
            "mcp.enabled" => self.mcp.enabled,
            "mcp.fullImages" => self.mcp.full_images,
            "ai.fullImages" => self.ai.full_images,
            k if k.starts_with("mcp.tools.") => self.mcp.tool_on(&k["mcp.tools.".len()..]),
            "ui.searchAlwaysOnTop" => self.ui.search_always_on_top,
            "ui.homeLatest" => self.ui.home_latest,
            "ui.startMinimized" => self.ui.start_minimized,
            "ui.donateHidden" => self.ui.donate_hidden,
            "ocr.enabled" => self.ocr.enabled,
            "ai.enabled" => self.ai.enabled,
            "ai.chatHistory" => self.ai.chat_history,
            "ai.askEnabled" => self.ai.ask_enabled,
            "ai.ruleAssist" => self.ai.rule_assist,
            "ai.localVision" => self.ai.local_vision,
            "ai.rulePlaceholders" => self.ai.rule_placeholders,
            "update.auto" => self.update.auto,
            _ => return None,
        })
    }
}

impl HotkeySettings {
    pub fn get(&self, action: &str) -> &str {
        match action {
            "search" => &self.search,
            "pause" => &self.pause,
            "replay" => &self.replay,
            "panic" => &self.panic,
            "timeline" => &self.timeline,
            "home" => &self.home,
            "lock" => &self.lock,
            _ => "",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerformanceSettings {
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub mode: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub battery_mode: String,
    #[serde(deserialize_with = "deser_or_default")]
    pub custom: Vec<String>,
    pub limit_npu: i32,
    pub limit_graphics: i32,
    pub limit_cpu: i32,
    pub limit_memory_mb: i32,
    #[serde(deserialize_with = "deser_or_default")]
    pub device_order: Vec<String>,
    #[serde(deserialize_with = "deser_or_default")]
    pub devices_off: Vec<String>,
    pub hardware_moved: bool,
}

impl Default for PerformanceSettings {
    fn default() -> Self {
        Self {
            mode: "normal".to_string(),
            battery_mode: "low".to_string(),
            custom: Vec::new(),
            limit_npu: 0,
            limit_graphics: 0,
            limit_cpu: 0,
            limit_memory_mb: 0,
            device_order: Vec::new(),
            devices_off: Vec::new(),
            hardware_moved: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateSettings {
    pub auto: bool,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self { auto: true }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeveloperSettings {
    pub mode: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OcrSettings {
    pub enabled: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub engine: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub languages: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub device: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub model: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub precision: String,
}

impl Default for OcrSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            engine: "onnx".to_string(),
            languages: "auto".to_string(),
            device: "auto".to_string(),
            model: "auto".to_string(),
            precision: "auto".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AiSettings {
    pub enabled: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub provider: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub endpoint: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub model: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub share: String,
    pub chat_max_hits: i32,
    pub chat_max_images: i32,
    pub daily_requests: i32,
    pub daily_tokens: i64,
    pub chat_history: bool,
    pub full_images: bool,
    pub ask_enabled: bool,
    pub rule_assist: bool,
    pub local_vision: bool,
    pub rule_placeholders: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub local_api: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub local_cloud_model: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub local_checked_model: String,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "gemini".to_string(),
            endpoint: String::new(),
            model: String::new(),
            share: "textImages".to_string(),
            chat_max_hits: 8,
            chat_max_images: 3,
            daily_requests: 200,
            daily_tokens: 500_000,
            chat_history: true,
            full_images: false,
            ask_enabled: true,
            rule_assist: true,
            local_vision: false,
            rule_placeholders: true,
            local_api: "openai".to_string(),
            local_cloud_model: String::new(),
            local_checked_model: String::new(),
        }
    }
}

pub struct AiShare;

impl AiShare {
    pub const METADATA: &'static str = "metadata";
    pub const TEXT: &'static str = "text";
    pub const TEXT_IMAGES: &'static str = "textImages";
    pub const ALL: [&'static str; 3] = [Self::TEXT_IMAGES, Self::TEXT, Self::METADATA];

    pub fn rank(share: Option<&str>) -> i32 {
        match share {
            Some(Self::METADATA) => 0,
            Some(Self::TEXT) => 1,
            Some(Self::TEXT_IMAGES) => 2,
            _ => -1,
        }
    }
}

pub struct AiDefaults;

impl AiDefaults {
    pub const GEMINI: &'static str = "gemini";
    pub const OPEN_AI: &'static str = "openai-compatible";
    pub const CLAUDE: &'static str = "claude";
    pub const LOCAL: &'static str = "local";
    pub const PROVIDERS: [&'static str; 4] = [Self::GEMINI, Self::OPEN_AI, Self::CLAUDE, Self::LOCAL];
    pub const LOCAL_OLLAMA: &'static str = "local-ollama";
    pub const LOCAL_PORTS: [(u16, &'static str); 3] = [(11434, "Ollama"), (1234, "LM Studio"), (8080, "llama.cpp")];

    pub fn wire(provider: &str) -> &str {
        if provider == Self::LOCAL { Self::OPEN_AI } else { provider }
    }

    pub fn key_optional(provider: &str) -> bool {
        provider == Self::OPEN_AI || provider == Self::LOCAL
    }

    pub fn chat_provider(a: &AiSettings) -> &str {
        if Self::is_local(a) && a.local_api.eq_ignore_ascii_case("ollama") { Self::LOCAL_OLLAMA } else { &a.provider }
    }

    pub fn is_local(a: &AiSettings) -> bool {
        a.provider == Self::LOCAL
    }

    pub fn sends_images(a: &AiSettings) -> bool {
        !Self::is_local(a) || a.local_vision
    }

    pub fn share_rank(a: &AiSettings) -> i32 {
        let rank = AiShare::rank(Some(&a.share));
        if Self::sends_images(a) { rank } else { rank.min(AiShare::rank(Some(AiShare::TEXT))) }
    }

    pub fn share_sent(a: &AiSettings) -> &str {
        if a.share == AiShare::TEXT_IMAGES && !Self::sends_images(a) { AiShare::TEXT } else { &a.share }
    }

    pub fn ask_on(a: &AiSettings) -> bool {
        a.enabled && a.ask_enabled
    }

    pub fn rule_assist_on(a: &AiSettings) -> bool {
        a.enabled && a.rule_assist
    }

    pub fn rule_placeholders(a: &AiSettings) -> bool {
        a.rule_placeholders || Self::leaves_pc(a) || Self::unchecked(a)
    }

    // PRIVACY: a Local AI model counts as running on this PC only after the server at this address proved it.
    pub fn unchecked(a: &AiSettings) -> bool {
        Self::is_local(a)
            && !a.model.trim().is_empty()
            && !Self::leaves_pc(a)
            && a.local_checked_model != Self::checked_mark(&a.model, &Self::effective_endpoint(a))
    }

    pub fn unconfirmed(a: &AiSettings) -> bool {
        Self::unchecked(a)
            && a.local_checked_model == Self::unconfirmed_mark(&a.model, &Self::effective_endpoint(a))
    }

    pub fn unconfirmed_mark(model: &str, endpoint: &str) -> String {
        format!("? {}", Self::checked_mark(model, endpoint))
    }

    pub fn checked_mark(model: &str, endpoint: &str) -> String {
        let endpoint = endpoint.trim().trim_end_matches('/').to_ascii_lowercase();
        format!("{} {}", model.trim(), endpoint.strip_suffix("/v1").unwrap_or(&endpoint))
    }

    // PRIVACY: the one answer to "does this AI setup send data off this PC"; a Local AI model counts when its name or the server's own list says so.
    pub fn leaves_pc(a: &AiSettings) -> bool {
        let m = a.model.trim();
        !Self::is_local(a) || (!m.is_empty() && m == a.local_cloud_model.trim()) || Self::local_model_leaves_pc(m, "")
    }

    pub fn listed_model<'a>(server: &str, mut ids: impl Iterator<Item = &'a str> + Clone, model: &str) -> Option<usize> {
        let model = model.trim();
        let tagged = model.rsplit('/').next().is_some_and(|n| n.is_empty() || n.contains(':'));
        ids.clone().position(|id| id == model).or_else(|| {
            (server == "Ollama" && !tagged).then(|| ids.position(|id| id.strip_suffix(":latest") == Some(model))).flatten()
        })
    }

    // PRIVACY: Local servers can forward to a cloud; vendor prefixes count unless the name is an open-weight model a local server really runs.
    pub fn local_model_leaves_pc(model: &str, owned_by: &str) -> bool {
        let m = model.trim().to_ascii_lowercase();
        let o = owned_by.trim().to_ascii_lowercase();
        let open_weights = o != "openai"
            && (m.starts_with("openai/gpt-oss") || (m.starts_with("google/") && m.contains("gemma")));
        m.ends_with("-cloud")
            || m.ends_with(":cloud")
            || m.contains("-cloud:")
            || m.starts_with("openrouter/")
            || o.contains("openrouter")
            || o.contains("litellm")
            || (o != "ollama"
                && !open_weights
                && ["openai/", "anthropic/", "gemini/", "google/", "azure/", "bedrock/"]
                    .iter()
                    .any(|p| m.starts_with(p)))
    }

    pub fn endpoint(provider: &str) -> &'static str {
        match provider {
            Self::OPEN_AI => "https://api.openai.com/v1",
            Self::LOCAL => "http://127.0.0.1:11434/v1",
            Self::CLAUDE => "https://api.anthropic.com",
            _ => "https://generativelanguage.googleapis.com",
        }
    }

    pub fn model(provider: &str) -> &'static str {
        match provider {
            Self::OPEN_AI => "gpt-6-luna",
            Self::CLAUDE => "claude-opus-5-5",
            Self::LOCAL => "",
            _ => "gemini-3.8-flash",
        }
    }

    pub fn effective_endpoint(a: &AiSettings) -> String {
        let trimmed = a.endpoint.trim();
        if trimmed.is_empty() {
            Self::endpoint(&a.provider).to_string()
        } else {
            trimmed.trim_end_matches('/').to_string()
        }
    }

    pub fn effective_model(a: &AiSettings) -> String {
        let trimmed = a.model.trim();
        if trimmed.is_empty() {
            Self::model(&a.provider).to_string()
        } else {
            trimmed.to_string()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UiSettings {
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub theme: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub catppuccin_accent: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub language: String,
    pub search_always_on_top: bool,
    pub start_minimized: bool,
    pub home_latest: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub motion: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub onboarded: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub donate_shown: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub whats_new_seen: String,
    pub donate_hidden: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub settings_collapsed: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub notices_hidden: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub notices_snoozed: String,
    pub bypass_notice: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub hardware_notice: String,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            catppuccin_accent: "mauve".to_string(),
            language: "auto".to_string(),
            search_always_on_top: true,
            start_minimized: true,
            home_latest: false,
            motion: "system".to_string(),
            onboarded: String::new(),
            donate_shown: String::new(),
            whats_new_seen: String::new(),
            donate_hidden: false,
            settings_collapsed: String::new(),
            notices_hidden: String::new(),
            notices_snoozed: String::new(),
            bypass_notice: false,
            hardware_notice: String::new(),
        }
    }
}

pub const SETUP_THEME_VALUE: &str = "SetupTheme";

pub const UI_THEMES: &[&str] = &[
    "system",
    "light",
    "dark",
    "high-contrast",
    "catppuccin-latte",
    "catppuccin-frappe",
    "catppuccin-macchiato",
    "catppuccin-mocha",
];

pub const UI_LANGUAGES: &[&str] = &["auto", "en", "ja", "ko", "de", "zh-CN", "es", "fr", "pt-BR", "vi", "ru"];

pub const UI_MOTIONS: &[&str] = &["system", "full", "reduced"];

pub const CATPPUCCIN_ACCENTS: &[&str] = &[
    "rosewater", "flamingo", "pink", "mauve", "red", "maroon", "peach", "yellow", "green", "teal", "sky",
    "sapphire", "blue", "lavender",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CaptureSettings {
    pub consented: bool,
    pub enabled: bool,
    pub interval_ms: i32,
    #[serde(deserialize_with = "deser_or_default")]
    pub monitors: Vec<i32>,
    pub max_width: i32,
    pub dhash_threshold: i32,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub dirty_min_percent: f64,
    pub event_triggers: bool,
    pub pause_on_fullscreen: bool,
    pub ignore_wallpaper: bool,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            consented: false,
            enabled: true,
            interval_ms: 2000,
            monitors: Vec::new(),
            max_width: 1280,
            dhash_threshold: 6,
            dirty_min_percent: 15.0,
            event_triggers: true,
            pause_on_fullscreen: true,
            ignore_wallpaper: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeyframeSettings {
    pub enabled: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub format: String,
    pub quality: i32,
    pub thumb_cache_mb: i32,
}

impl Default for KeyframeSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            format: "avif".to_string(),
            quality: 75,
            thumb_cache_mb: 64,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplaySettings {
    pub enabled: bool,
    pub seconds: i32,
    pub fps: i32,
    pub bitrate_kbps: i32,
    pub audio: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub encoder: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub encoder_adapter: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub layout: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub resolution: String,
    pub scale_percent: i32,
    pub during_fullscreen: bool,
    pub encrypt_exports: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub export_dir: String,
    pub notify: bool,
    pub searchable: bool,
    pub sample_seconds: i32,
}

impl ReplaySettings {
    pub const FPS_CHOICES: [i32; 16] = [
        10, 15, 24, 25, 30, 48, 50, 60, 72, 75, 90, 100, 120, 144, 165, 240,
    ];
}

impl Default for ReplaySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            seconds: 120,
            fps: 30,
            bitrate_kbps: 6000,
            audio: true,
            encoder: "auto".to_string(),
            encoder_adapter: "auto".to_string(),
            layout: "composited".to_string(),
            resolution: "native".to_string(),
            scale_percent: 100,
            during_fullscreen: true,
            encrypt_exports: true,
            export_dir: String::new(),
            notify: true,
            searchable: true,
            sample_seconds: 5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IndexSettings {
    pub dim: i32,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub weak_match_below: f64,
}

impl Default for IndexSettings {
    fn default() -> Self {
        Self {
            dim: 768,
            weak_match_below: 0.65,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RetentionSettings {
    pub days: i32,
    pub progressive_after_days: i32,
    pub progressive_over_days: i32,
}

impl Default for RetentionSettings {
    fn default() -> Self {
        Self {
            days: 30,
            progressive_after_days: 7,
            progressive_over_days: 30,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StorageSettings {
    pub min_free_gb: i32,
    pub max_gb: i32,
    pub overwrite: bool,
}

impl StorageSettings {
    pub const FLOOR_MB: i64 = 100;
    pub const FLOOR_RESUME_MB: i64 = 200;
    pub const FLOOR_PAUSE_DETAIL: &'static str = "drive-nearly-full";
    pub const FLOOR_OVERWRITE_DETAIL: &'static str = "drive-nearly-full-overwrite";
}

impl Default for StorageSettings {
    fn default() -> Self {
        Self {
            min_free_gb: 25,
            max_gb: 20,
            overwrite: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioSettings {
    pub system: bool,
    pub mic: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub language: String,
    pub max_segment_s: i32,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub whisper_model: String,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            system: false,
            mic: false,
            language: "auto".to_string(),
            max_segment_s: 30,
            whisper_model: "auto".to_string(),
        }
    }
}

pub const WHISPER_MODELS: [&str; 4] = ["auto", "large-v3-turbo", "small", "base"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrivacySettings {
    #[serde(deserialize_with = "deser_or_default")]
    pub deny_processes: Vec<String>,
    #[serde(deserialize_with = "deser_or_default")]
    pub deny_path_prefixes: Vec<String>,
    #[serde(deserialize_with = "deser_or_default")]
    pub deny_title_patterns: Vec<String>,
    pub honor_display_affinity: bool,
    pub pause_on_lock: bool,
    pub browser_badge_detection: bool,
    pub nsfw_filter: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub nsfw_level: String,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub nsfw_threshold: f64,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub nsfw_precision: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub nsfw_device: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub nsfw_gpu_adapter: String,
    pub nsfw_text: bool,
    pub panic_purge_minutes: i32,
    pub record_site: bool,
    pub search_history: bool,
    pub search_history_max: i32,
    pub redact_passwords: bool,
    pub redact_cards: bool,
    pub redact_ids: bool,
    pub redact_birth_dates: bool,
    pub redact_emails: bool,
    pub redact_phones: bool,
    pub redact_names: bool,
    pub redact_addresses: bool,
    pub require_text_recognition: bool,
}

impl Default for PrivacySettings {
    fn default() -> Self {
        Self {
            deny_processes: [
                "1Password.exe",
                "Bitwarden.exe",
                "KeePass.exe",
                "KeePassXC.exe",
                "Dashlane.exe",
                "LastPass.exe",
                "ProtonPass.exe",
                "Enpass.exe",
                "RoboForm.exe",
                "mstsc.exe",
                "VMConnect.exe",
                "msrdc.exe",
                "Windows365.exe",
                "CredentialUIBroker.exe",
                "consent.exe",
                "LogonUI.exe",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            deny_path_prefixes: Vec::new(),
            deny_title_patterns: [
                "InPrivate",
                "Incognito",
                "Private Browsing",
                "Private browsing",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            honor_display_affinity: true,
            pause_on_lock: true,
            browser_badge_detection: true,
            nsfw_filter: true,
            nsfw_level: crate::nsfw::LEVEL_NEW_INSTALL.to_string(),
            nsfw_threshold: 0.8,
            nsfw_precision: "auto".to_string(),
            nsfw_device: "auto".to_string(),
            nsfw_gpu_adapter: "auto".to_string(),
            nsfw_text: true,
            panic_purge_minutes: 0,
            record_site: true,
            search_history: true,
            search_history_max: 100,
            redact_passwords: true,
            redact_cards: true,
            redact_ids: true,
            redact_birth_dates: true,
            redact_emails: false,
            redact_phones: false,
            redact_names: false,
            redact_addresses: false,
            require_text_recognition: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InferenceSettings {
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub device: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub runtime: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub gpu_adapter: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub model_dir: String,
    pub image_tokens: i32,
    pub idle_exit_s: i32,
    pub fake: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub edition: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub laptop_mode: String,
    pub cpu_threads: i32,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub embedding_precision: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub embedding_model: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub ner_precision: String,
    pub residency_enabled: bool,
    pub amd_experimental: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub amd_mode: String,
    pub amd_packages: bool,
}

impl InferenceSettings {
    pub fn amd_choice(&self) -> AmdMode {
        match self.amd_mode.trim() {
            "off" => AmdMode::Off,
            "on" => AmdMode::On,
            _ if self.amd_experimental => AmdMode::On,
            _ => AmdMode::Auto,
        }
    }

    pub fn amd_packages_allowed(&self) -> bool {
        self.amd_choice() == AmdMode::On && (self.amd_packages || self.amd_experimental)
    }
}

pub const AMD_MODES: [&str; 3] = ["auto", "on", "off"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmdMode {
    Auto,
    On,
    Off,
}

impl Default for InferenceSettings {
    fn default() -> Self {
        Self {
            device: "auto".to_string(),
            runtime: "auto".to_string(),
            gpu_adapter: "auto".to_string(),
            model_dir: String::new(),
            image_tokens: 0,
            idle_exit_s: 120,
            fake: false,
            edition: "full".to_string(),
            laptop_mode: "npuElseCpu".to_string(),
            cpu_threads: 0,
            embedding_precision: "auto".to_string(),
            embedding_model: "auto".to_string(),
            ner_precision: "auto".to_string(),
            residency_enabled: false,
            amd_experimental: false,
            amd_mode: "auto".to_string(),
            amd_packages: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GovernanceSettings {
    pub eco_qos: bool,
    pub defer_cpu_percent: i32,
    pub defer_gpu_percent: i32,
    pub pause_on_battery: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub gpu_yield: String,
}

impl Default for GovernanceSettings {
    fn default() -> Self {
        Self {
            eco_qos: true,
            defer_cpu_percent: 70,
            defer_gpu_percent: 60,
            pause_on_battery: true,
            gpu_yield: "cpu".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SecuritySettings {
    pub exclude_own_windows: bool,
    pub require_unlock: bool,
    pub unlock_timeout_min: i32,
    pub foreground_relock_min: i32,
    pub background_relock_min: i32,
    pub memory_isolation: bool,
    pub lock_on_session_lock: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub key_protection: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub unlock_method: String,
    pub os_integrity: bool,
    pub bypass: crate::bypass::BypassTerms,
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self {
            exclude_own_windows: true,
            require_unlock: true,
            unlock_timeout_min: 15,
            foreground_relock_min: 30,
            background_relock_min: 0,
            memory_isolation: true,
            lock_on_session_lock: true,
            key_protection: "auto".to_string(),
            unlock_method: "hello".to_string(),
            os_integrity: false,
            bypass: crate::bypass::BypassTerms::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HotkeySettings {
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub search: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub pause: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub replay: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub panic: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub timeline: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub home: String,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub lock: String,
}

impl Default for HotkeySettings {
    fn default() -> Self {
        Self {
            search: "Win+Shift+J".to_string(),
            pause: "Ctrl+Alt+P".to_string(),
            replay: "Ctrl+Alt+R".to_string(),
            panic: "Ctrl+Alt+Shift+X".to_string(),
            timeline: String::new(),
            home: String::new(),
            lock: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadClient {
    pub key: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcSettings {
    pub enabled: bool,
    pub pipe_name: String,
    pub allow_control: bool,
    pub allow_purge: bool,
    pub allow_thumbnails: bool,
    pub allow_clients: Vec<String>,
    pub read_clients: Vec<ReadClient>,
    pub read_blocked: Vec<ReadClient>,
    pub work_while_locked: bool,
    pub max_results: i32,
    pub default_results: i32,
    pub max_response_bytes: i32,
    pub max_search_per_minute: i32,
    pub max_pause_s: i32,
    pub idle_timeout_s: i32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct IpcSettingsRaw {
    enabled: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pipe_name: String,
    allow_control: bool,
    allow_purge: bool,
    allow_thumbnails: bool,
    #[serde(deserialize_with = "deser_or_default")]
    allow_clients: Vec<String>,
    #[serde(deserialize_with = "deser_or_default")]
    read_clients: Vec<ReadClient>,
    #[serde(deserialize_with = "deser_or_default")]
    read_blocked: Vec<ReadClient>,
    work_while_locked: Option<bool>,
    require_unlocked: Option<bool>,
    max_results: i32,
    default_results: i32,
    max_response_bytes: i32,
    max_search_per_minute: i32,
    max_pause_s: i32,
    idle_timeout_s: i32,
}

impl Default for IpcSettingsRaw {
    fn default() -> Self {
        let d = IpcSettings::default();
        Self {
            enabled: d.enabled,
            pipe_name: d.pipe_name,
            allow_control: d.allow_control,
            allow_purge: d.allow_purge,
            allow_thumbnails: d.allow_thumbnails,
            allow_clients: d.allow_clients,
            read_clients: d.read_clients,
            read_blocked: d.read_blocked,
            work_while_locked: None,
            require_unlocked: None,
            max_results: d.max_results,
            default_results: d.default_results,
            max_response_bytes: d.max_response_bytes,
            max_search_per_minute: d.max_search_per_minute,
            max_pause_s: d.max_pause_s,
            idle_timeout_s: d.idle_timeout_s,
        }
    }
}

impl<'de> Deserialize<'de> for IpcSettings {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = IpcSettingsRaw::deserialize(d)?;
        let work_while_locked = match (raw.work_while_locked, raw.require_unlocked) {
            (Some(w), _) => w,
            (None, Some(req)) => !req,
            (None, None) => true,
        };
        Ok(Self {
            enabled: raw.enabled,
            pipe_name: raw.pipe_name,
            allow_control: raw.allow_control,
            allow_purge: raw.allow_purge,
            allow_thumbnails: raw.allow_thumbnails,
            allow_clients: raw.allow_clients,
            read_clients: raw.read_clients,
            read_blocked: raw.read_blocked,
            work_while_locked,
            max_results: raw.max_results,
            default_results: raw.default_results,
            max_response_bytes: raw.max_response_bytes,
            max_search_per_minute: raw.max_search_per_minute,
            max_pause_s: raw.max_pause_s,
            idle_timeout_s: raw.idle_timeout_s,
        })
    }
}

impl Default for IpcSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            pipe_name: "BetterRecall".to_string(),
            allow_control: false,
            allow_purge: false,
            allow_thumbnails: false,
            allow_clients: Vec::new(),
            read_clients: Vec::new(),
            read_blocked: Vec::new(),
            work_while_locked: true,
            max_results: 50,
            default_results: 10,
            max_response_bytes: 262_144,
            max_search_per_minute: 60,
            max_pause_s: 86_400,
            idle_timeout_s: 300,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GateSettings {
    pub enabled: bool,
    pub allow_outside_trigger: bool,
    #[serde(deserialize_with = "deser_or_default")]
    pub write_folders: Vec<String>,
    #[serde(deserialize_with = "deser_or_default")]
    pub allow_hosts: Vec<String>,
    pub protect_system: bool,
    #[serde(deserialize_with = "deser_or_default")]
    pub outside_clients: Vec<String>,
    #[serde(deserialize_with = "deser_or_default")]
    pub outside_blocked: Vec<String>,
    #[serde(deserialize_with = "deser_or_default")]
    pub watch_folders: Vec<String>,
    pub screenshots_out: bool,
    pub screenshots_out_confirm: bool,
}

impl Default for GateSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            allow_outside_trigger: false,
            write_folders: vec![r"%USERPROFILE%\Documents\BetterRecall Gate".to_string()],
            allow_hosts: Vec::new(),
            protect_system: true,
            outside_clients: Vec::new(),
            outside_blocked: Vec::new(),
            watch_folders: Vec::new(),
            screenshots_out: false,
            screenshots_out_confirm: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IntegrationsSettings {
    pub http: bool,
    pub webhooks: bool,
    pub home_assistant: bool,
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub home_assistant_url: String,
    pub local_api: bool,
    pub local_api_port: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpSettings {
    pub enabled: bool,
    pub full_images: bool,
    pub tools: BTreeMap<String, bool>,
}

impl McpSettings {
    pub fn tool_on(&self, name: &str) -> bool {
        crate::mcp_tools::mcp_tool(name)
            .is_some_and(|d| self.tools.get(d.name).copied().unwrap_or(d.default_on))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LogSettings {
    #[serde(deserialize_with = "deser_string_default_on_null")]
    pub level: String,
}

impl Default for LogSettings {
    fn default() -> Self {
        Self {
            level: "error".to_string(),
        }
    }
}

pub fn all_hotkeys(h: &HotkeySettings) -> [&str; 7] {
    [
        &h.search,
        &h.pause,
        &h.replay,
        &h.panic,
        &h.timeline,
        &h.home,
        &h.lock,
    ]
}

pub fn hotkey_ok(h: &HotkeySettings, s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    let Some(target) = Hotkey::parse(s) else {
        return false;
    };
    all_hotkeys(h)
        .into_iter()
        .filter(|o| Hotkey::parse(o) == Some(target))
        .count()
        == 1
}

pub fn valid_hotkey(s: &str) -> bool {
    Hotkey::parse(s).is_some()
}

pub fn valid_ocr_languages(v: &str) -> bool {
    if v == "auto" {
        return true;
    }
    if v.trim().is_empty() || v.encode_utf16().count() > 128 {
        return false;
    }
    let parts: Vec<&str> = v.split(',').map(str::trim).collect();
    parts.len() <= 16 && parts.iter().all(|p| is_ocr_language_code(p))
}

fn is_ocr_language_code(p: &str) -> bool {
    let (lang, rest) = match p.split_once('-') {
        Some((l, r)) => (l, Some(r)),
        None => (p, None),
    };
    if !(2..=3).contains(&lang.len()) || !lang.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    match rest {
        None => true,
        Some(sub) => (2..=4).contains(&sub.len()) && sub.bytes().all(|b| b.is_ascii_alphabetic()),
    }
}

pub fn valid_pipe_name(name: &str) -> bool {
    let b = PipeNames::base(name).as_bytes();
    (1..=64).contains(&b.len())
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        && !PipeNames::reserved(name)
}

pub fn valid_ai_model(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=128).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && b[1..].iter().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'/' | b'@' | b'-')
        })
}

pub fn valid_ai_endpoint(url: &str) -> bool {
    if url.trim().is_empty() || url.encode_utf16().count() > 512 {
        return false;
    }
    let t = url.trim();
    if t.contains('?')
        || t.contains('#')
        || t.bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return false;
    }
    let Some((scheme_raw, after_scheme)) = t.split_once("://") else {
        return false;
    };
    let is_https = scheme_raw.eq_ignore_ascii_case("https");
    let is_http = scheme_raw.eq_ignore_ascii_case("http");
    if !is_https && !is_http {
        return false;
    }
    let authority = after_scheme.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let is_bracketed = authority.starts_with('[');
    let (host, port_opt) = if let Some(rest) = authority.strip_prefix('[') {
        let Some((ipv6, after_bracket)) = rest.split_once(']') else {
            return false;
        };
        if ipv6.parse::<Ipv6Addr>().is_err() {
            return false;
        }
        let port = if after_bracket.is_empty() {
            None
        } else if let Some(p) = after_bracket.strip_prefix(':') {
            Some(p)
        } else {
            return false;
        };
        (ipv6, port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if host.is_empty() || (!is_bracketed && host.contains(':')) {
        return false;
    }
    if let Some(p) = port_opt
        && (p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u16>().is_err())
    {
        return false;
    }
    if host.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()) {
        return false;
    }
    if is_https {
        return true;
    }
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(ip4) = host.parse::<Ipv4Addr>() {
        return ip4.is_loopback();
    }
    if let Ok(ip6) = host.parse::<Ipv6Addr>() {
        return ip6.is_loopback();
    }
    false
}

pub fn is_loopback_endpoint(url: &str) -> bool {
    let Some((_, after)) = url.trim().split_once("://") else {
        return false;
    };
    let authority = after.split('/').next().unwrap_or("");
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split_once(']').map(|(h, _)| h).unwrap_or("")
    } else {
        authority.rsplit_once(':').map(|(h, _)| h).unwrap_or(authority)
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(ip4) = host.parse::<Ipv4Addr>() {
        return ip4.is_loopback();
    }
    host.parse::<Ipv6Addr>().is_ok_and(|ip6| ip6.is_loopback())
}

pub fn is_abs_path(p: &str) -> bool {
    if p.trim().is_empty() {
        return false;
    }
    if p.chars().any(|c| c == '|' || (c as u32) < 32) {
        return false;
    }
    crate::layout::is_path_fully_qualified(p)
}

fn abs_or_empty(p: &str) -> bool {
    p.is_empty() || is_abs_path(p)
}

fn valid_gate_write_folder(p: &str) -> bool {
    let n = p.encode_utf16().count();
    if !(1..=260).contains(&n) || p.trim().is_empty() {
        return false;
    }
    if p.chars().any(|c| c == '|' || (c as u32) < 32) {
        return false;
    }
    if is_abs_path(p) {
        return true;
    }
    const PREFIX: &str = "%USERPROFILE%";
    p.len() >= PREFIX.len()
        && p.is_char_boundary(PREFIX.len())
        && p[..PREFIX.len()].eq_ignore_ascii_case(PREFIX)
        && (p.len() == PREFIX.len() || matches!(p.as_bytes()[PREFIX.len()], b'\\' | b'/'))
}

fn valid_gate_host(h: &str) -> bool {
    let b = h.as_bytes();
    if !(1..=253).contains(&b.len()) {
        return false;
    }
    h.split('.').all(|label| {
        let lb = label.as_bytes();
        (1..=63).contains(&lb.len())
            && (lb[0].is_ascii_lowercase() || lb[0].is_ascii_digit())
            && (lb[lb.len() - 1].is_ascii_lowercase() || lb[lb.len() - 1].is_ascii_digit())
            && lb
                .iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
    })
}

pub fn valid_home_assistant_url(v: &str) -> bool {
    if v.is_empty() || v.len() > 256 || v.contains(char::is_whitespace) || v.contains(['@', '?', '#', '\\']) {
        return false;
    }
    let lower = v.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")) else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let (host, port) = if let Some(r) = authority.strip_prefix('[') {
        let Some((h, tail)) = r.split_once(']') else {
            return false;
        };
        if h.is_empty() || !h.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.') {
            return false;
        }
        match tail {
            "" => (h, None),
            t => match t.strip_prefix(':') {
                Some(p) => (h, Some(p)),
                None => return false,
            },
        }
    } else {
        match authority.split_once(':') {
            Some((h, p)) => {
                if h.is_empty() || !h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.') {
                    return false;
                }
                (h, Some(p))
            }
            None => {
                if authority.is_empty() || !authority.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.') {
                    return false;
                }
                (authority, None)
            }
        }
    };
    !host.is_empty()
        && port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.parse::<u16>().is_ok_and(|n| n > 0))
}

fn non_empty_trimmed_len_128(s: &str) -> bool {
    let n = s.encode_utf16().count();
    (1..=128).contains(&n) && !s.trim().is_empty()
}

pub const IMAGE_TOKEN_BUDGETS: [i32; 3] = [70, 140, 280];
pub const IMAGE_TOKEN_FALLBACK: i32 = 140;

pub fn format_image_tokens(setting: i32, resolved: i32) -> String {
    if setting == 0 {
        format!("Automatic ({resolved})")
    } else {
        resolved.to_string()
    }
}

pub const FOREGROUND_RELOCK_MIN: [i32; 3] = [15, 30, 60];
pub const BACKGROUND_RELOCK_MIN: [i32; 6] = [0, 5, 10, 15, 30, 60];

fn range_i32(v: i32, lo: i32, hi: i32) -> bool {
    (lo..=hi).contains(&v)
}

fn range_f64(v: f64, lo: f64, hi: f64) -> bool {
    !v.is_nan() && (lo..=hi).contains(&v)
}

fn strings_ok(a: &[String], each: impl Fn(&str) -> bool) -> bool {
    a.len() <= 1024 && a.iter().all(|x| each(x))
}

pub const INFERENCE_RUNTIMES: [&str; 4] = ["auto", "openvino", "ort", "directml"];

pub fn valid_runtime_pair(inf: &InferenceSettings) -> bool {
    matches!(
        (inf.runtime.as_str(), inf.device.as_str()),
        ("auto", _) | ("openvino", "npu" | "gpu" | "cpu") | ("ort", "cpu") | ("directml", "gpu")
    )
}

pub const READ_CLIENTS_MAX: usize = 256;

// PRIVACY: the command line's own key would stand for every program that starts it, so it is never stored.
fn readers_ok(list: &[ReadClient]) -> bool {
    let text = |s: &str, max: usize| {
        !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control)
    };
    list.len() <= READ_CLIENTS_MAX
        && list
            .iter()
            .all(|c| text(&c.key, 512) && text(&c.name, 1024) && !c.key.starts_with("install:"))
}

fn valid_own_percent(v: i32) -> bool {
    v == 0 || range_i32(v, crate::performance::LIMIT_PERCENT_MIN, crate::performance::LIMIT_PERCENT_MAX)
}

fn valid_device_list(list: &[String]) -> bool {
    list.len() <= crate::performance::DEVICE_LIST_MAX
        && strings_ok(list, |d| !d.trim().is_empty() && d.len() <= 512 && !d.chars().any(char::is_control))
}

pub fn validate_settings(s: &Settings) -> Option<&'static str> {
    let rules: &[(&'static str, bool)] = &[
        (
            "mcp.tools",
            s.mcp.tools.len() <= crate::mcp_tools::MCP_TOOLS.len()
                && s.mcp.tools.keys().all(|k| crate::mcp_tools::mcp_tool(k).is_some()),
        ),
        ("capture.intervalMs", range_i32(s.capture.interval_ms, 500, 60_000)),
        (
            "capture.monitors",
            s.capture.monitors.len() <= 64
                && s.capture.monitors.iter().all(|&m| (0..64).contains(&m)),
        ),
        ("capture.maxWidth", range_i32(s.capture.max_width, 640, 3840)),
        ("capture.dhashThreshold", range_i32(s.capture.dhash_threshold, 0, 32)),
        ("capture.dirtyMinPercent", range_f64(s.capture.dirty_min_percent, 0.0, 100.0)),
        (
            "keyframes.format",
            ["avif", "webp", "jxl", "jpeg"].contains(&s.keyframes.format.as_str()),
        ),
        ("keyframes.quality", range_i32(s.keyframes.quality, 30, 95)),
        ("keyframes.thumbCacheMb", range_i32(s.keyframes.thumb_cache_mb, 8, 1024)),
        ("replay.seconds", range_i32(s.replay.seconds, 15, 600)),
        ("replay.fps", ReplaySettings::FPS_CHOICES.contains(&s.replay.fps)),
        ("replay.bitrateKbps", range_i32(s.replay.bitrate_kbps, 500, 50_000)),
        (
            "replay.encoder",
            ["auto", "av1", "hevc", "h264"].contains(&s.replay.encoder.as_str()),
        ),
        ("replay.encoderAdapter", non_empty_trimmed_len_128(&s.replay.encoder_adapter)),
        (
            "replay.layout",
            ["composited", "perMonitor"].contains(&s.replay.layout.as_str()),
        ),
        (
            "replay.resolution",
            ["native", "2160p", "1440p", "1080p", "900p", "720p", "540p", "scale"]
                .contains(&s.replay.resolution.as_str()),
        ),
        ("replay.scalePercent", range_i32(s.replay.scale_percent, 25, 100)),
        ("replay.exportDir", abs_or_empty(&s.replay.export_dir)),
        ("index.dim", matches!(s.index.dim, 768 | 512 | 256)),
        ("index.weakMatchBelow", range_f64(s.index.weak_match_below, 0.0, 1.0)),
        ("retention.days", range_i32(s.retention.days, 1, 3650)),
        ("audio.language", WhisperLanguages::is_valid(&s.audio.language)),
        ("audio.maxSegmentS", range_i32(s.audio.max_segment_s, 5, 30)),
        (
            "audio.whisperModel",
            WHISPER_MODELS.contains(&s.audio.whisper_model.as_str()),
        ),
        (
            "privacy.denyProcesses",
            strings_ok(&s.privacy.deny_processes, |x| {
                let n = x.trim().encode_utf16().count();
                (1..=260).contains(&n)
            }),
        ),
        (
            "privacy.denyPathPrefixes",
            strings_ok(&s.privacy.deny_path_prefixes, is_abs_path),
        ),
        (
            "privacy.denyTitlePatterns",
            strings_ok(&s.privacy.deny_title_patterns, |x| {
                let n = x.encode_utf16().count();
                (1..=256).contains(&n)
            }),
        ),
        (
            "privacy.nsfwLevel",
            crate::nsfw::NSFW_LEVELS.contains(&s.privacy.nsfw_level.as_str()),
        ),
        ("privacy.nsfwThreshold", range_f64(s.privacy.nsfw_threshold, 0.01, 0.99)),
        (
            "privacy.nsfwPrecision",
            crate::nsfw::NSFW_PRECISIONS.contains(&s.privacy.nsfw_precision.as_str()),
        ),
        (
            "privacy.nsfwDevice",
            ["auto", "npu", "igpu", "gpu", "cpu"].contains(&s.privacy.nsfw_device.as_str()),
        ),
        ("privacy.nsfwGpuAdapter", non_empty_trimmed_len_128(&s.privacy.nsfw_gpu_adapter)),
        (
            "inference.embeddingModel",
            crate::embedding_models::EMBEDDING_MODELS.contains(&s.inference.embedding_model.as_str()),
        ),
        ("privacy.panicPurgeMinutes", range_i32(s.privacy.panic_purge_minutes, 0, 1440)),
        ("privacy.searchHistoryMax", range_i32(s.privacy.search_history_max, 10, 1000)),
        (
            "inference.device",
            ["auto", "npu", "gpu", "cpu"].contains(&s.inference.device.as_str()),
        ),
        ("inference.runtime", valid_runtime_pair(&s.inference)),
        ("inference.gpuAdapter", non_empty_trimmed_len_128(&s.inference.gpu_adapter)),
        ("inference.modelDir", abs_or_empty(&s.inference.model_dir)),
        ("inference.imageTokens", matches!(s.inference.image_tokens, 0 | 70 | 140 | 280)),
        ("inference.idleExitS", range_i32(s.inference.idle_exit_s, 10, 3600)),
        (
            "inference.edition",
            crate::edition::EDITIONS.contains(&s.inference.edition.as_str()),
        ),
        (
            "inference.laptopMode",
            crate::laptop_power::LAPTOP_MODES.contains(&s.inference.laptop_mode.as_str()),
        ),
        ("inference.amdMode", AMD_MODES.contains(&s.inference.amd_mode.as_str())),
        (
            "inference.cpuThreads",
            range_i32(s.inference.cpu_threads, 0, crate::cpu_threads::CPU_THREADS_MAX),
        ),
        (
            "inference.embeddingPrecision",
            crate::embedding_models::EMBEDDING_PRECISIONS
                .contains(&s.inference.embedding_precision.as_str()),
        ),
        (
            "inference.nerPrecision",
            crate::ner_models::NER_PRECISIONS.contains(&s.inference.ner_precision.as_str()),
        ),
        ("governance.deferCpuPercent", range_i32(s.governance.defer_cpu_percent, 10, 100)),
        ("governance.deferGpuPercent", range_i32(s.governance.defer_gpu_percent, 10, 100)),
        (
            "governance.gpuYield",
            crate::gpu_yield::GPU_YIELD_MODES.contains(&s.governance.gpu_yield.as_str()),
        ),
        ("security.unlockTimeoutMin", range_i32(s.security.unlock_timeout_min, 1, 1440)),
        (
            "security.foregroundRelockMin",
            FOREGROUND_RELOCK_MIN.contains(&s.security.foreground_relock_min),
        ),
        (
            "security.backgroundRelockMin",
            BACKGROUND_RELOCK_MIN.contains(&s.security.background_relock_min),
        ),
        (
            "security.keyProtection",
            ["auto", "tpm", "passphrase", "dpapi"].contains(&s.security.key_protection.as_str()),
        ),
        ("hotkeys.search", hotkey_ok(&s.hotkeys, &s.hotkeys.search)),
        ("hotkeys.pause", hotkey_ok(&s.hotkeys, &s.hotkeys.pause)),
        ("hotkeys.replay", hotkey_ok(&s.hotkeys, &s.hotkeys.replay)),
        ("hotkeys.panic", hotkey_ok(&s.hotkeys, &s.hotkeys.panic)),
        ("hotkeys.timeline", hotkey_ok(&s.hotkeys, &s.hotkeys.timeline)),
        ("hotkeys.home", hotkey_ok(&s.hotkeys, &s.hotkeys.home)),
        ("hotkeys.lock", hotkey_ok(&s.hotkeys, &s.hotkeys.lock)),
        ("ipc.pipeName", valid_pipe_name(&s.ipc.pipe_name)),
        ("ipc.allowClients", strings_ok(&s.ipc.allow_clients, is_abs_path)),
        ("ipc.readClients", readers_ok(&s.ipc.read_clients)),
        ("ipc.readBlocked", readers_ok(&s.ipc.read_blocked)),
        ("ipc.maxResults", range_i32(s.ipc.max_results, 1, 200)),
        ("ipc.defaultResults", range_i32(s.ipc.default_results, 1, s.ipc.max_results)),
        ("ipc.maxResponseBytes", range_i32(s.ipc.max_response_bytes, 4096, 1_048_576)),
        ("ipc.maxSearchPerMinute", range_i32(s.ipc.max_search_per_minute, 1, 600)),
        ("ipc.maxPauseS", range_i32(s.ipc.max_pause_s, 60, 604_800)),
        ("ipc.idleTimeoutS", range_i32(s.ipc.idle_timeout_s, 10, 3600)),
        (
            "log.level",
            ["debug", "info", "warn", "error"].contains(&s.log.level.as_str()),
        ),
        ("ui.theme", UI_THEMES.contains(&s.ui.theme.as_str())),
        ("ui.catppuccinAccent", CATPPUCCIN_ACCENTS.contains(&s.ui.catppuccin_accent.as_str())),
        ("ui.language", UI_LANGUAGES.contains(&s.ui.language.as_str())),
        ("ui.motion", UI_MOTIONS.contains(&s.ui.motion.as_str())),
        (
            "ui.onboarded",
            s.ui.onboarded.len() <= 32
                && s.ui.onboarded.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'),
        ),
        (
            "ui.donateShown",
            s.ui.donate_shown.len() <= 32
                && s.ui.donate_shown.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'),
        ),
        (
            "ui.whatsNewSeen",
            s.ui.whats_new_seen.len() <= 32
                && s.ui.whats_new_seen.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'),
        ),
        (
            "ui.settingsCollapsed",
            s.ui.settings_collapsed.len() <= 256
                && s.ui.settings_collapsed.bytes().all(|b| b.is_ascii_alphabetic() || b == b','),
        ),
        (
            "ui.noticesHidden",
            s.ui.notices_hidden.len() <= 256
                && s.ui.notices_hidden.bytes().all(|b| b.is_ascii_alphanumeric() || b == b','),
        ),
        (
            "ui.noticesSnoozed",
            s.ui.notices_snoozed.len() <= 256
                && s.ui.notices_snoozed.bytes().all(|b| b.is_ascii_alphanumeric() || b == b',' || b == b':'),
        ),
        ("ui.hardwareNotice", ["", "new", "told"].contains(&s.ui.hardware_notice.as_str())),
        ("ocr.engine", ["onnx", "windows"].contains(&s.ocr.engine.as_str())),
        ("ocr.languages", valid_ocr_languages(&s.ocr.languages)),
        ("ocr.model", crate::ocr_models::OCR_MODELS.contains(&s.ocr.model.as_str())),
        (
            "ocr.precision",
            crate::ocr_models::OCR_PRECISIONS.contains(&s.ocr.precision.as_str()),
        ),
        (
            "ocr.device",
            ["auto", "npu", "igpu", "gpu", "cpu"].contains(&s.ocr.device.as_str()),
        ),
        ("replay.sampleSeconds", range_i32(s.replay.sample_seconds, 2, 60)),
        (
            "security.unlockMethod",
            ["hello", "password"].contains(&s.security.unlock_method.as_str()),
        ),
        ("ai.provider", AiDefaults::PROVIDERS.contains(&s.ai.provider.as_str())),
        (
            "ai.endpoint",
            (s.ai.endpoint.is_empty() || valid_ai_endpoint(&s.ai.endpoint))
                && (s.ai.provider != AiDefaults::LOCAL || is_loopback_endpoint(&AiDefaults::effective_endpoint(&s.ai))),
        ),
        (
            "ai.model",
            s.ai.model.is_empty() || valid_ai_model(&s.ai.model),
        ),
        (
            "ai.localCloudModel",
            s.ai.local_cloud_model.is_empty() || valid_ai_model(&s.ai.local_cloud_model),
        ),
        (
            "ai.localCheckedModel",
            s.ai.local_checked_model.len() <= 1024 && !s.ai.local_checked_model.contains(char::is_control),
        ),
        (
            "retention.progressiveAfterDays",
            range_i32(s.retention.progressive_after_days, 0, 3650),
        ),
        (
            "retention.progressiveOverDays",
            range_i32(s.retention.progressive_over_days, 1, 3650),
        ),
        ("storage.minFreeGb", range_i32(s.storage.min_free_gb, 0, 10_000)),
        ("storage.maxGb", range_i32(s.storage.max_gb, 1, 20_000)),
        ("ai.share", AiShare::ALL.contains(&s.ai.share.as_str())),
        ("ai.chatMaxHits", range_i32(s.ai.chat_max_hits, 1, 20)),
        ("ai.chatMaxImages", range_i32(s.ai.chat_max_images, 0, 8)),
        (
            "performance.mode",
            crate::performance::PERF_MODES.contains(&s.performance.mode.as_str()),
        ),
        (
            "performance.batteryMode",
            crate::performance::PERF_MODES.contains(&s.performance.battery_mode.as_str()),
        ),
        (
            "performance.custom",
            s.performance
                .custom
                .iter()
                .all(|k| crate::performance::MODE_KEYS.contains(&k.as_str()))
                && s.performance.custom.len() <= crate::performance::MODE_KEYS.len(),
        ),
        ("performance.limitNpu", valid_own_percent(s.performance.limit_npu)),
        ("performance.limitGraphics", valid_own_percent(s.performance.limit_graphics)),
        ("performance.limitCpu", valid_own_percent(s.performance.limit_cpu)),
        (
            "performance.limitMemoryMb",
            s.performance.limit_memory_mb == 0
                || range_i32(
                    s.performance.limit_memory_mb,
                    crate::performance::LIMIT_MEMORY_MIN_MB,
                    crate::performance::LIMIT_MEMORY_MAX_MB,
                ),
        ),
        ("performance.deviceOrder", valid_device_list(&s.performance.device_order)),
        ("performance.devicesOff", valid_device_list(&s.performance.devices_off)),
        (
            "gate.writeFolders",
            s.gate.write_folders.len() <= 20
                && s.gate.write_folders.iter().all(|f| valid_gate_write_folder(f)),
        ),
        (
            "gate.watchFolders",
            s.gate.watch_folders.len() <= 20
                && s.gate.watch_folders.iter().all(|f| valid_gate_write_folder(f)),
        ),
        (
            "gate.allowHosts",
            s.gate.allow_hosts.len() <= 20
                && s.gate.allow_hosts.iter().all(|h| valid_gate_host(h)),
        ),
        (
            "notifications.muted",
            s.notifications.muted.len() <= crate::notifications::MUTED_MAX
                && s.notifications.muted.iter().all(|m| crate::notifications::valid_muted_id(m)),
        ),
        (
            "integrations.localApiPort",
            s.integrations.local_api_port == 0 || (1024..=65535).contains(&s.integrations.local_api_port),
        ),
        (
            "integrations.homeAssistantUrl",
            s.integrations.home_assistant_url.is_empty()
                || valid_home_assistant_url(&s.integrations.home_assistant_url),
        ),
    ];
    for (key, ok) in rules {
        if !ok {
            return Some(key);
        }
    }
    if !range_i32(s.ai.daily_requests, 0, 100_000) {
        return Some("ai.dailyRequests");
    }
    if !(0..=1_000_000_000).contains(&s.ai.daily_tokens) {
        return Some("ai.dailyTokens");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_routes_of_a_local_server_are_recognized_s20_f7() {
        let _why = br_testwhy::why!("s20 F7: the UI copy of the cloud model check missed LiteLLM vendor prefixes; one shared check, and open-weight models a local server really runs are not flagged");
        let leaves = AiDefaults::local_model_leaves_pc;
        for m in ["gpt-oss:120b-cloud", "x:cloud", "openrouter/auto", "anthropic/claude-x", "openai/gpt-x", "gemini/pro", "azure/x", "bedrock/x", "gemini/gemma-3-27b-it", "bedrock/openai.gpt-oss-120b"] {
            assert!(leaves(m, ""), "{m}");
        }
        assert!(leaves("my-alias", "litellm"));
        assert!(leaves("openai/gpt-oss-120b", "openai"));
        for m in ["qwen3:8b", "openai/gpt-oss-20b", "google/gemma-3-4b"] {
            assert!(!leaves(m, ""), "{m}");
            assert!(!leaves(m, "organization_owner"), "{m}");
        }
        assert!(!leaves("google/anything", "ollama"));
    }

    #[test]
    fn home_assistant_url_is_validated_in_core() {
        let _why = br_testwhy::why!("s20 verified 2026-12-21: integrations.homeAssistantUrl had UI-only checks; core refuses userinfo, query, fragment, bad host/port, over 256");
        for ok in ["http://homeassistant.local:8123", "https://ha.example.com/", "http://192.168.1.5:8123", "http://[fd00::1]:8123", "https://example.com/ha"] {
            assert!(valid_home_assistant_url(ok), "{ok}");
        }
        for bad in ["", "ftp://x", "http://", "http://user:pw@host", "http://h/?a=1", "http://h/#x", "http://h:0", "http://h:99999", "http://h :1", "http://h_x", "http://[zz]"] {
            assert!(!valid_home_assistant_url(bad), "{bad}");
        }
        assert!(!valid_home_assistant_url(&format!("https://{}.com", "a".repeat(260))));
        let mut s = Settings::default();
        s.integrations.home_assistant_url = "http://u:p@h".to_string();
        assert_eq!(validate_settings(&s), Some("integrations.homeAssistantUrl"));
        s.integrations.home_assistant_url.clear();
        assert_eq!(validate_settings(&s), None);
    }

    #[test]
    fn gpu_yield_null_deserializes_to_empty_string() {
        let _why = br_testwhy::why!("37076dd: null governance.gpuYield in settings JSON must deserialize to empty string and fail validation instead of crashing load");
        let s: Settings = serde_json::from_str(r#"{"governance":{"gpuYield":null}}"#).unwrap();
        assert_eq!(s.governance.gpu_yield, "");
        assert_eq!(validate_settings(&s), Some("governance.gpuYield"));
    }

    #[test]
    fn image_tokens_defaults_to_auto_validates_and_keeps_stored_140() {
        let _why = br_testwhy::why!("documented: inference.imageTokens defaults to 0 (Auto), allows only 0/70/140/280, and preserves stored 140 (agents.md 3.10)");
        let mut s = Settings::default();
        assert_eq!(s.inference.image_tokens, 0);
        assert_eq!(validate_settings(&s), None);

        for valid in [0, 70, 140, 280] {
            s.inference.image_tokens = valid;
            assert_eq!(validate_settings(&s), None, "valid={valid}");
        }
        s.inference.image_tokens = 35;
        assert_eq!(validate_settings(&s), Some("inference.imageTokens"));

        let stored: Settings = serde_json::from_str(r#"{"inference":{"imageTokens":140}}"#).unwrap();
        assert_eq!(stored.inference.image_tokens, 140);
        assert_eq!(validate_settings(&stored), None);

        assert_eq!(format_image_tokens(0, 140), "Automatic (140)");
        assert_eq!(format_image_tokens(0, 280), "Automatic (280)");
        assert_eq!(format_image_tokens(140, 140), "140");
    }

    #[test]
    fn embedding_precision_defaults_to_auto_and_validates() {
        let _why = br_testwhy::why!("documented: inference.embeddingPrecision defaults to auto and accepts only auto, fp16 or int8 (agents.md 3.10)");
        let mut s = Settings::default();
        assert_eq!(s.inference.embedding_precision, "auto");
        assert_eq!(validate_settings(&s), None);

        for valid in ["auto", "fp16", "int8"] {
            s.inference.embedding_precision = valid.to_string();
            assert_eq!(validate_settings(&s), None, "valid={valid}");
        }
        for invalid in ["", "fp32", "bf16"] {
            s.inference.embedding_precision = invalid.to_string();
            assert_eq!(
                validate_settings(&s),
                Some("inference.embeddingPrecision"),
                "invalid={invalid}"
            );
        }
    }

    #[test]
    fn nsfw_level_validates() {
        let _why = br_testwhy::why!("documented: privacy.nsfwLevel defaults to balanced (Normal with a second look, 0.8.0) and accepts only fast, balanced or strongest (agents.md 3.10)");
        let mut s = Settings::default();
        assert_eq!(s.privacy.nsfw_level, "balanced");
        assert_eq!(validate_settings(&s), None);

        for valid in ["fast", "balanced", "strongest"] {
            s.privacy.nsfw_level = valid.to_string();
            assert_eq!(validate_settings(&s), None, "valid={valid}");
        }
        for invalid in ["", "max", "STRONGEST"] {
            s.privacy.nsfw_level = invalid.to_string();
            assert_eq!(
                validate_settings(&s),
                Some("privacy.nsfwLevel"),
                "invalid={invalid}"
            );
        }
    }

    #[test]
    fn nsfw_precision_validates() {
        let _why = br_testwhy::why!("documented: privacy.nsfwPrecision defaults to auto and accepts only auto, fp32, fp16 or int8 (agents.md 3.10)");
        let mut s = Settings::default();
        assert_eq!(s.privacy.nsfw_precision, "auto");
        assert_eq!(validate_settings(&s), None);

        for valid in ["auto", "fp32", "fp16", "int8"] {
            s.privacy.nsfw_precision = valid.to_string();
            assert_eq!(validate_settings(&s), None, "valid={valid}");
        }
        for invalid in ["", "bf16", "INT8"] {
            s.privacy.nsfw_precision = invalid.to_string();
            assert_eq!(
                validate_settings(&s),
                Some("privacy.nsfwPrecision"),
                "invalid={invalid}"
            );
        }
    }

    #[test]
    fn runtime_pairs_validate() {
        let _why = br_testwhy::why!("documented: inference.runtime validates paired device rules (auto+any, openvino+npu/gpu/cpu, ort+cpu, directml+gpu) (agents.md 3.10)");
        for (runtime, device, ok) in [
            ("auto", "auto", true),
            ("auto", "npu", true),
            ("openvino", "npu", true),
            ("openvino", "gpu", true),
            ("openvino", "cpu", true),
            ("openvino", "auto", false),
            ("ort", "cpu", true),
            ("ort", "npu", false),
            ("directml", "gpu", true),
            ("directml", "npu", false),
            ("DirectML", "gpu", false),
        ] {
            let mut s = Settings::default();
            s.inference.runtime = runtime.to_string();
            s.inference.device = device.to_string();
            let got = validate_settings(&s);
            if ok {
                assert_eq!(None, got, "{runtime}+{device}");
            } else {
                assert_eq!(Some("inference.runtime"), got, "{runtime}+{device}");
            }
        }
    }

    #[test]
    fn performance_validates() {
        let _why = br_testwhy::why!("documented: performance.mode and performance.batteryMode accept only the 6 PERF_MODES values (agents.md 3.10)");
        let mut s = Settings::default();
        for m in crate::performance::PERF_MODES {
            s.performance.mode = m.to_string();
            s.performance.battery_mode = m.to_string();
            assert_eq!(None, validate_settings(&s));
        }
        s.performance.mode = "turbo".to_string();
        assert_eq!(Some("performance.mode"), validate_settings(&s));
        s.performance.mode = "normal".to_string();
        s.performance.battery_mode = "ultra".to_string();
        assert_eq!(Some("performance.batteryMode"), validate_settings(&s));
    }

    #[test]
    fn unknown_custom_key_rejected() {
        let _why = br_testwhy::why!("documented: performance.custom rejects keys outside MODE_KEYS such as privacy.pauseOnLock (agents.md 3.10)");
        let mut s = Settings::default();
        s.performance.custom = vec!["capture.intervalMs".to_string()];
        assert_eq!(None, validate_settings(&s));
        s.performance.custom = vec!["privacy.pauseOnLock".to_string()];
        assert_eq!(Some("performance.custom"), validate_settings(&s));
    }
}
