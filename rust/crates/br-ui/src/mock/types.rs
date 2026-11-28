// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Data models and formatting helpers ported from `BetterRecall.Contracts` (`Models.cs`,
//! `Settings.cs`) and `BetterRecall.UI.Logic` (`ViewModels.cs`).

#![allow(dead_code)]

use chrono::{DateTime, Datelike, Local, Timelike, Utc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureKind {
    Screen,
    Audio,
    Replay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    Hybrid,
    Text,
    Vector,
}

#[derive(Debug, Clone)]
pub struct CaptureMeta {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    pub monitor: i32,
    pub duration_ms: i32,
    pub has_thumb: bool,
    pub embedded: bool,
    pub site: String,
    pub replay_id: Option<String>,
    pub replay_offset_ms: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct CaptureDetail {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    pub text: String,
    pub has_thumb: bool,
    pub duration_s: Option<i32>,
    pub site: String,
    pub replay_id: Option<String>,
    pub replay_offset_ms: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub q: String,
    pub limit: usize,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub app: Option<String>,
    pub site: Option<String>,
    pub kinds: Option<Vec<CaptureKind>>,
    pub mode: SearchMode,
}

impl SearchQuery {
    pub fn simple(q: impl Into<String>) -> Self {
        Self {
            q: q.into(),
            limit: 60,
            from: None,
            to: None,
            app: None,
            site: None,
            kinds: None,
            mode: SearchMode::Hybrid,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    pub score: f32,
    pub snippet: String,
    pub has_thumb: bool,
    pub duration_s: Option<i32>,
    pub cosine: Option<f32>,
    pub text_match: bool,
    pub weak: bool,
    pub site: String,
    pub replay_id: Option<String>,
    pub replay_offset_ms: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct SearchResponse {
    pub count: usize,
    pub truncated: bool,
    pub took_ms: u64,
    pub results: Vec<SearchHit>,
    pub degraded: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FacetCount {
    pub name: String,
    pub count: usize,
}

#[derive(Debug, Clone)]
pub struct FacetsReply {
    pub apps: Vec<FacetCount>,
    pub sites: Vec<FacetCount>,
}

#[derive(Debug, Clone)]
pub struct HistoryEntry {
    pub q: String,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioState {
    pub system: bool,
    pub mic: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueState {
    pub pending: i32,
}

#[derive(Debug, Clone)]
pub struct StoreStats {
    pub rows: i64,
    pub bytes: i64,
    pub thumb_bytes: i64,
    pub oldest: Option<DateTime<Utc>>,
    pub newest: Option<DateTime<Utc>>,
    pub pending_embeddings: i32,
    pub vectors: i64,
}

#[derive(Debug, Clone)]
pub struct AgentStatus {
    pub capturing: bool,
    pub paused: bool,
    pub paused_until: Option<DateTime<Utc>>,
    pub pause_reason: Option<String>,
    pub locked: bool,
    pub unlocked_until: Option<DateTime<Utc>>,
    pub audio: AudioState,
    pub queue: QueueState,
    pub device: String,
    pub store: StoreStats,
    pub retention_days: i32,
    pub hotkeys_failed: Vec<String>,
    pub warnings: Vec<String>,
    pub user_paused: bool,
    pub unlock_needs: String,
}

#[derive(Debug, Clone)]
pub struct ReplayClip {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub duration_ms: i32,
    pub bytes: i64,
    pub encrypted: bool,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct AuditEntry {
    pub ts: DateTime<Utc>,
    pub pipe: String,
    pub client_pid: i32,
    pub client_image: String,
    pub verb: String,
    pub result_count: i32,
    pub query_sha256: String,
}

#[derive(Debug, Clone)]
pub struct PasswordStatus {
    pub set: bool,
    pub hello_available: bool,
    pub retry_after_s: i32,
}

#[derive(Debug, Clone)]
pub struct AiUsage {
    pub day: String,
    pub requests: i32,
    pub tokens: i64,
    pub request_limit: i32,
    pub token_limit: i64,
}

#[derive(Debug, Clone)]
pub struct AiStatus {
    pub enabled: bool,
    pub key_set: bool,
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub usage: Option<AiUsage>,
    pub local: bool,
}

#[derive(Debug, Clone)]
pub struct ChatSource {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    pub site: String,
    pub replay_id: Option<String>,
    pub replay_offset_ms: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct ChatSummary {
    pub id: String,
    pub title: String,
    pub created: DateTime<Utc>,
    pub updated: DateTime<Utc>,
    pub messages: usize,
}

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub seq: usize,
    pub ts: DateTime<Utc>,
    pub role: String,
    pub text: String,
    pub sources: Vec<ChatSource>,
}

#[derive(Debug, Clone)]
pub struct ChatDetail {
    pub chat: ChatSummary,
    pub messages: Vec<ChatMessage>,
    pub approved: bool,
}

// ---- Bench models ----

#[derive(Debug, Clone)]
pub struct GpuInfo {
    pub name: String,
    pub vendor: String,
    pub integrated: bool,
    pub vram_mb: i64,
    pub luid: String,
    pub driver: String,
    pub codecs: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct NpuInfo {
    pub name: String,
    pub driver: String,
}

#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub index: i32,
    pub width: i32,
    pub height: i32,
    pub refresh_hz: i32,
    pub adapter: String,
}

#[derive(Debug, Clone)]
pub struct HardwareInfo {
    pub cpu: String,
    pub cores: i32,
    pub threads: i32,
    pub ram_mb: i64,
    pub has_battery: bool,
    pub gpus: Vec<GpuInfo>,
    pub npu: Option<NpuInfo>,
    pub monitors: Vec<MonitorInfo>,
    pub os: String,
}

#[derive(Debug, Clone)]
pub struct BenchDevice {
    pub device: String,
    pub ep: String,
    pub ok: bool,
    pub image_ms: f64,
    pub text_ms: f64,
    pub cosine: f64,
    pub error: Option<String>,
    pub model: Option<String>,
    pub compile_ms: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct TokenBench {
    pub device: String,
    pub image_tokens: i32,
    pub image_ms: f64,
}

#[derive(Debug, Clone)]
pub struct BenchResult {
    pub chosen: String,
    pub devices: Vec<BenchDevice>,
    pub tokens: Vec<TokenBench>,
}

#[derive(Debug, Clone)]
pub struct EncoderBench {
    pub adapter: String,
    pub codec: String,
    pub api: String,
    pub layout: String,
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub ok: bool,
    pub encode_ms_p95: f64,
    pub cpu_percent: f64,
    pub working_set_mb: i64,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CaptureBench {
    pub tick_ms: f64,
    pub keyframe_encode_ms: f64,
    pub cross_adapter_ms: f64,
    pub keyframe_encoder: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SearchBench {
    pub rows: i64,
    pub vector_ms: f64,
    pub hybrid_ms: f64,
}

#[derive(Debug, Clone)]
pub struct Recommendation {
    pub key: String,
    pub value: String,
    pub current: String,
    pub reason: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct BenchReport {
    pub ts: DateTime<Utc>,
    pub took_ms: i64,
    pub hardware: HardwareInfo,
    pub inference: Option<BenchResult>,
    pub encoders: Vec<EncoderBench>,
    pub capture: Option<CaptureBench>,
    pub search: Option<SearchBench>,
    pub recommendations: Vec<Recommendation>,
}

// ---- Models & Update ----

#[derive(Debug, Clone)]
pub struct ModelComponent {
    pub id: String,
    pub title: String,
    pub description: String,
    pub sets: Vec<String>,
    pub bytes: i64,
    pub state: String,
}

#[derive(Debug, Clone)]
pub struct ModelsList {
    pub models_dir: String,
    pub repo: String,
    pub revision: String,
    pub components: Vec<ModelComponent>,
    pub full_bytes: i64,
    pub minimal_bytes: i64,
    pub free_bytes: i64,
    pub downloading: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateStatus {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub available: bool,
    pub can_install: bool,
    pub reason: Option<String>,
    pub notes_url: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub installer_bytes: Option<i64>,
    pub state: String,
    pub downloaded_version: Option<String>,
    pub last_check: Option<DateTime<Utc>>,
    pub auto: bool,
    pub error: Option<String>,
}

// ---- Settings (ported from BetterRecall.Contracts/Settings.cs) ----

#[derive(Debug, Clone)]
pub struct CaptureSettings {
    pub consented: bool,
    pub enabled: bool,
    pub interval_ms: i32,
    pub monitors: Vec<i32>,
    pub max_width: i32,
    pub dhash_threshold: i32,
    pub dirty_min_percent: f64,
    pub event_triggers: bool,
    pub pause_on_fullscreen: bool,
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
        }
    }
}

#[derive(Debug, Clone)]
pub struct KeyframeSettings {
    pub enabled: bool,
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

#[derive(Debug, Clone)]
pub struct ReplaySettings {
    pub enabled: bool,
    pub seconds: i32,
    pub fps: i32,
    pub bitrate_kbps: i32,
    pub audio: bool,
    pub encoder: String,
    pub encoder_adapter: String,
    pub layout: String,
    pub resolution: String,
    pub scale_percent: i32,
    pub during_fullscreen: bool,
    pub encrypt_exports: bool,
    pub export_dir: String,
    pub notify: bool,
    pub searchable: bool,
    pub sample_seconds: i32,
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

#[derive(Debug, Clone)]
pub struct IndexSettings {
    pub dim: i32,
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

#[derive(Debug, Clone)]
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

#[derive(Debug, Clone)]
pub struct StorageSettings {
    pub min_free_gb: i32,
    pub max_gb: i32,
    pub overwrite: bool,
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

#[derive(Debug, Clone)]
pub struct AudioSettings {
    pub system: bool,
    pub mic: bool,
    pub language: String,
    pub max_segment_s: i32,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            system: false,
            mic: false,
            language: "auto".to_string(),
            max_segment_s: 30,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PrivacySettings {
    pub deny_processes: Vec<String>,
    pub deny_path_prefixes: Vec<String>,
    pub deny_title_patterns: Vec<String>,
    pub honor_display_affinity: bool,
    pub pause_on_lock: bool,
    pub browser_badge_detection: bool,
    pub nsfw_filter: bool,
    pub nsfw_threshold: f64,
    pub nsfw_grid: i32,
    pub nsfw_detector: bool,
    pub nsfw_detector_threshold: f64,
    pub nsfw_device: String,
    pub nsfw_gpu_adapter: String,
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
            nsfw_threshold: 0.8,
            nsfw_grid: 1,
            nsfw_detector: true,
            nsfw_detector_threshold: 0.4,
            nsfw_device: "auto".to_string(),
            nsfw_gpu_adapter: "auto".to_string(),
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
        }
    }
}

#[derive(Debug, Clone)]
pub struct InferenceSettings {
    pub device: String,
    pub gpu_adapter: String,
    pub model_dir: String,
    pub image_tokens: i32,
    pub idle_exit_s: i32,
    pub fake: bool,
}

impl Default for InferenceSettings {
    fn default() -> Self {
        Self {
            device: "auto".to_string(),
            gpu_adapter: "auto".to_string(),
            model_dir: String::new(),
            image_tokens: 140,
            idle_exit_s: 120,
            fake: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GovernanceSettings {
    pub eco_qos: bool,
    pub defer_cpu_percent: i32,
    pub defer_gpu_percent: i32,
    pub pause_on_battery: bool,
}

impl Default for GovernanceSettings {
    fn default() -> Self {
        Self {
            eco_qos: true,
            defer_cpu_percent: 70,
            defer_gpu_percent: 60,
            pause_on_battery: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SecuritySettings {
    pub exclude_own_windows: bool,
    pub require_unlock: bool,
    pub unlock_timeout_min: i32,
    pub memory_isolation: bool,
    pub lock_on_session_lock: bool,
    pub key_protection: String,
    pub unlock_method: String,
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self {
            exclude_own_windows: true,
            require_unlock: true,
            unlock_timeout_min: 15,
            memory_isolation: true,
            lock_on_session_lock: true,
            key_protection: "auto".to_string(),
            unlock_method: "hello".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HotkeySettings {
    pub search: String,
    pub pause: String,
    pub replay: String,
    pub panic: String,
    pub timeline: String,
    pub home: String,
    pub lock: String,
}

impl Default for HotkeySettings {
    fn default() -> Self {
        Self {
            search: "Ctrl+Alt+Space".to_string(),
            pause: "Ctrl+Alt+P".to_string(),
            replay: "Ctrl+Alt+R".to_string(),
            panic: "Ctrl+Alt+Shift+X".to_string(),
            timeline: String::new(),
            home: String::new(),
            lock: String::new(),
        }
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

#[derive(Debug, Clone)]
pub struct IpcSettings {
    pub enabled: bool,
    pub pipe_name: String,
    pub allow_control: bool,
    pub allow_purge: bool,
    pub allow_thumbnails: bool,
    pub allow_clients: Vec<String>,
    pub require_unlocked: bool,
    pub max_results: i32,
    pub default_results: i32,
    pub max_response_bytes: i32,
    pub max_search_per_minute: i32,
    pub max_pause_s: i32,
    pub idle_timeout_s: i32,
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
            require_unlocked: true,
            max_results: 50,
            default_results: 10,
            max_response_bytes: 262_144,
            max_search_per_minute: 60,
            max_pause_s: 86_400,
            idle_timeout_s: 300,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct McpSettings {
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct LogSettings {
    pub level: String,
}

impl Default for LogSettings {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct UiSettings {
    pub theme: String,
    pub search_always_on_top: bool,
    pub start_minimized: bool,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            search_always_on_top: true,
            start_minimized: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OcrSettings {
    pub enabled: bool,
    pub engine: String,
    pub languages: String,
    pub device: String,
}

impl Default for OcrSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            engine: "onnx".to_string(),
            languages: "auto".to_string(),
            device: "auto".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AiSettings {
    pub enabled: bool,
    pub provider: String,
    pub endpoint: String,
    pub model: String,
    pub share: String,
    pub chat_max_hits: i32,
    pub chat_max_images: i32,
    pub daily_requests: i32,
    pub daily_tokens: i64,
    pub chat_history: bool,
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
        }
    }
}

impl AiSettings {
    pub fn effective_endpoint(&self) -> String {
        let trimmed = self.endpoint.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        match self.provider.as_str() {
            "openai-compatible" => "https://api.openai.com/v1".to_string(),
            "claude" => "https://api.anthropic.com".to_string(),
            _ => "https://generativelanguage.googleapis.com".to_string(),
        }
    }

    pub fn effective_model(&self) -> String {
        let trimmed = self.model.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        match self.provider.as_str() {
            "openai-compatible" => "gpt-6-luna".to_string(),
            "claude" => "claude-opus-5-5".to_string(),
            _ => "gemini-3.8-flash".to_string(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct UpdateSettings {
    pub auto: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub capture: CaptureSettings,
    pub keyframes: KeyframeSettings,
    pub replay: ReplaySettings,
    pub index: IndexSettings,
    pub retention: RetentionSettings,
    pub storage: StorageSettings,
    pub audio: AudioSettings,
    pub privacy: PrivacySettings,
    pub inference: InferenceSettings,
    pub governance: GovernanceSettings,
    pub security: SecuritySettings,
    pub hotkeys: HotkeySettings,
    pub ipc: IpcSettings,
    pub mcp: McpSettings,
    pub log: LogSettings,
    pub ui: UiSettings,
    pub ocr: OcrSettings,
    pub ai: AiSettings,
    pub update: UpdateSettings,
}

impl Settings {
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        Some(match key {
            "capture.consented" => self.capture.consented,
            "capture.enabled" => self.capture.enabled,
            "capture.eventTriggers" => self.capture.event_triggers,
            "capture.pauseOnFullscreen" => self.capture.pause_on_fullscreen,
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
            "privacy.nsfwDetector" => self.privacy.nsfw_detector,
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
            "inference.fake" => self.inference.fake,
            "governance.ecoQos" => self.governance.eco_qos,
            "governance.pauseOnBattery" => self.governance.pause_on_battery,
            "security.excludeOwnWindows" => self.security.exclude_own_windows,
            "security.requireUnlock" => self.security.require_unlock,
            "security.memoryIsolation" => self.security.memory_isolation,
            "security.lockOnSessionLock" => self.security.lock_on_session_lock,
            "ipc.enabled" => self.ipc.enabled,
            "ipc.allowControl" => self.ipc.allow_control,
            "ipc.allowPurge" => self.ipc.allow_purge,
            "ipc.allowThumbnails" => self.ipc.allow_thumbnails,
            "ipc.requireUnlocked" => self.ipc.require_unlocked,
            "mcp.enabled" => self.mcp.enabled,
            "ui.searchAlwaysOnTop" => self.ui.search_always_on_top,
            "ui.startMinimized" => self.ui.start_minimized,
            "ocr.enabled" => self.ocr.enabled,
            "ai.enabled" => self.ai.enabled,
            "ai.chatHistory" => self.ai.chat_history,
            "update.auto" => self.update.auto,
            _ => return None,
        })
    }
}

// ---------------- Formatting helpers matching WinUI StatusText / PauseControl ----------------

pub fn format_bytes(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes.max(0) as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{:.0} {}", v, UNITS[i])
    } else {
        let rounded = (v * 10.0).round() / 10.0;
        if (rounded.fract()).abs() < 1e-6 {
            format!("{:.0} {}", rounded, UNITS[i])
        } else {
            format!("{rounded:.1} {}", UNITS[i])
        }
    }
}

pub fn format_int_commas(n: i64) -> String {
    let neg = n < 0;
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + usize::from(neg));
    if neg {
        out.push('-');
    }
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (digits.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Short en-US date (`M/d/yyyy`, e.g. `11/25/2026`), matching `ToLocalTime().ToString("d")`.
pub fn format_short_date(ts: DateTime<Utc>) -> String {
    let local: DateTime<Local> = ts.with_timezone(&Local);
    format!("{}/{}/{}", local.month(), local.day(), local.year())
}

/// Short en-US time (`h:mm AM/PM`, e.g. `8:35 PM`), matching `ToLocalTime().ToString("t")`.
pub fn format_short_time(ts: DateTime<Utc>) -> String {
    let local: DateTime<Local> = ts.with_timezone(&Local);
    let (is_pm, hour12) = local.hour12();
    let suffix = if is_pm { "PM" } else { "AM" };
    format!("{}:{:02} {}", hour12, local.minute(), suffix)
}

pub fn pause_reason_text(reason: Option<&str>) -> &'static str {
    match reason.unwrap_or("user") {
        "battery" => "on battery",
        "consent" => "waiting for your consent",
        "denylist" => "private window",
        "fullscreen" => "full-screen app",
        "ipc" => "by a script",
        "keylocked" => "waiting for passphrase",
        "storeerror" => "storage could not be opened, retrying",
        "keylost" => "data key missing, purge all in Danger zone to start over",
        "lock" => "session locked",
        "storage" => "storage limit",
        _ => "by you",
    }
}

pub fn device_display_text(device: &str) -> &str {
    if device.is_empty() || device.eq_ignore_ascii_case("none") {
        "Not loaded"
    } else {
        device
    }
}

pub fn is_user_paused(st: &AgentStatus) -> bool {
    st.user_paused
        || (st.paused && matches!(st.pause_reason.as_deref(), Some("user" | "ipc")))
}

pub fn pause_button_label(st: &AgentStatus) -> &'static str {
    if is_user_paused(st) {
        "Resume"
    } else {
        "Pause"
    }
}

/// First two status parts: capture state and lock state (matches `PauseControl.StateParts`).
pub fn status_state_parts(st: &AgentStatus, now: DateTime<Utc>) -> Vec<String> {
    let mut parts = Vec::with_capacity(2);
    if st.paused {
        let reason = pause_reason_text(st.pause_reason.as_deref());
        if let Some(until) = st.paused_until
            && until > now
        {
            parts.push(format!(
                "Paused: {reason}, until {}",
                format_short_time(until)
            ));
        } else {
            parts.push(format!("Paused: {reason}"));
        }
    } else {
        parts.push(if st.capturing {
            "Capturing".to_string()
        } else {
            "Not capturing".to_string()
        });
    }

    if st.locked {
        parts.push("Locked".to_string());
    } else if let Some(u) = st.unlocked_until {
        parts.push(format!("Unlocked until {}", format_short_time(u)));
    } else {
        parts.push("Unlocked".to_string());
    }
    parts
}

/// Detail parts for the bottom StatusBar, filtered by window width as in `StatusText.Fit`.
pub fn status_detail_parts(st: &AgentStatus, window_width: f32) -> Vec<String> {
    let mut parts = Vec::new();
    if window_width >= 700.0 && (st.audio.system || st.audio.mic) {
        parts.push(match (st.audio.system, st.audio.mic) {
            (true, true) => "System audio and microphone".to_string(),
            (true, false) => "System audio".to_string(),
            (false, true) => "Microphone".to_string(),
            (false, false) => unreachable!(),
        });
    }
    parts.push(format!("Device: {}", device_display_text(&st.device)));
    if st.locked {
        return parts;
    }
    if window_width >= 800.0 && st.queue.pending > 0 {
        parts.push(format!("{} waiting", st.queue.pending));
    }
    if window_width >= 1000.0 {
        parts.push(format!(
            "{} captures, {}",
            format_int_commas(st.store.rows),
            format_bytes(st.store.bytes)
        ));
    }
    parts
}
