// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Agent API abstraction (`AgentApi`) and deterministic in-process `MockAgent` ported from
//! `src/BetterRecall.UI/Logic/Mock/MockAgent.cs` and `MockBench.cs`.

pub mod agent;
pub mod types;

pub use agent::{MockAgent, MockOptions, effective_unlock_mode, render_fallback_bgra};
pub use types::*;

use std::path::PathBuf;

use br_contracts::{ChatEvent, ModelsProgress, UpdateProgress};
use br_core::CancelToken;
use chrono::{DateTime, Utc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentErrorKind {
    None,
    NotRunning,
    NotTrusted,
    Locked,
    NotOpen,
    Server,
    Protocol,
}

/// Known wire error strings from `src/BetterRecall.UI/Logic/AgentResult.cs`.
#[allow(dead_code)]
pub struct AgentErrors;

#[allow(dead_code)]
impl AgentErrors {
    pub const STORE_LOCKED: &'static str = "Store is locked.";
    pub const STORE_NOT_OPEN: &'static str = "Store is not open.";
    pub const UNLOCK_CANCELLED: &'static str = "Unlock cancelled.";
    pub const WRONG_PASSPHRASE: &'static str = "Wrong passphrase.";
    pub const UNLOCK_REQUIRED: &'static str = "Unlock required.";
    pub const PRESENCE_REQUIRED: &'static str = "Presence confirmation required.";
    /// 0.4.6 A4: `settings set` turning audio on without the speech models.
    pub const AUDIO_MODELS: &'static str = "Audio models are not installed.";
    pub const NOT_FOUND: &'static str = "Not found.";
    pub const INVALID_TOKEN: &'static str = "Invalid or expired token.";
    pub const INTERNAL: &'static str = "Internal error.";
    pub const CLIENT_NOT_ALLOWED: &'static str = "Client not allowed.";
    pub const INVALID_JSON: &'static str = "Invalid JSON.";
    pub const WRONG_PASSWORD: &'static str = "Wrong password.";
    pub const NO_PASSWORD: &'static str = "No unlock password is set.";
    pub const HELLO_NOT_CONFIGURED: &'static str = "Windows Hello is not set up.";
    pub const HELLO_DISABLED_BY_POLICY: &'static str = "Windows Hello is disabled by policy.";
    pub const HELLO_MISSING: &'static str =
        "Windows Hello is not available: unlock with the password (config security.unlockMethod).";
    pub const PURGED_DURING: &'static str = "A purge ran during the export; nothing was written.";
    pub const SETTINGS_UNREADABLE: &'static str =
        "settings.json could not be read. Reset the settings or fix the file first.";
    pub const PASSWORD_RULE: &'static str = "Password must be 6 to 256 characters.";
    pub const PASSWORD_IN_USE: &'static str = "Password in use (config security.unlockMethod).";
    pub const PASSPHRASE_RULE: &'static str = "A new passphrase must be 8 to 1024 characters.";
    pub const PASSPHRASE_FIRST: &'static str = "Set the passphrase first: with security.unlockMethod hello, unlock with the new passphrase, then switch to password.";
    pub const PASSPHRASE_NEEDED: &'static str =
        "Unlock with the data-key passphrase to change security.keyProtection.";
    pub const PASSPHRASE_NEEDS_HELLO: &'static str =
        "Passphrase key protection with security.unlockMethod hello requires Windows Hello.";
    pub const AI_OFF: &'static str = "Cloud describe is off (config ai.enabled).";
    pub const NO_API_KEY: &'static str = "API key not set.";
    pub const API_KEY_RULE: &'static str = "Invalid API key.";
    pub const NO_IMAGE: &'static str = "No image to describe.";
    pub const PROVIDER_UNREACHABLE: &'static str = "Provider unreachable.";
    pub const PROVIDER_TIMEOUT: &'static str = "Provider timed out.";

    /// True when the agent refused an action because fresh user presence is required.
    pub fn is_presence_required(error: &str) -> bool {
        error.starts_with(Self::PRESENCE_REQUIRED)
    }

    /// `"Invalid capture.intervalMs."` -> `Some("capture.intervalMs")`; anything else -> `None`.
    pub fn invalid_key(error: Option<&str>) -> Option<&str> {
        let e = error?;
        let key = e.strip_prefix("Invalid ")?.strip_suffix('.')?;
        if key.is_empty() || key.contains(' ') || key == "JSON" || key == "or expired token" {
            None
        } else {
            Some(key)
        }
    }

    /// `"Too many attempts. Try again in 900 s."` -> `Some(900)`.
    pub fn retry_after(error: Option<&str>) -> Option<i32> {
        let e = error?;
        let rest = e.strip_prefix("Too many attempts. Try again in ")?;
        let num = rest.strip_suffix(" s.")?;
        num.parse::<i32>().ok()
    }
}

/// Maps `AgentErrorKind` + raw wire error string to the user-facing text from WinUI `Resources.resw`.
pub fn friendly_error_text(kind: AgentErrorKind, error: Option<&str>) -> String {
    match kind {
        AgentErrorKind::NotRunning => "BetterRecall is not running".to_string(),
        AgentErrorKind::NotTrusted => "BetterRecall is not trusted".to_string(),
        AgentErrorKind::Locked => "The store is locked.".to_string(),
        AgentErrorKind::NotOpen => {
            "Your history cannot be shown because the store is not open. The banner says why."
                .to_string()
        }
        AgentErrorKind::Protocol => {
            "The agent sent a response this version cannot read.".to_string()
        }
        AgentErrorKind::None | AgentErrorKind::Server => friendly_server_error(error),
    }
}

/// Outcome of one `PurgeFlow.ConfirmFreshAsync` round after the user confirmed `shown` rows.
#[derive(Debug)]
pub enum FreshPurge {
    /// Purged with a fresh token (or the fresh preview / purge failed).
    Done(Result<usize, AgentError>),
    /// More rows match now than were confirmed: confirm this count first.
    More(usize),
}

/// `PurgeFlow.ConfirmFreshAsync`, one round: a purge token lives 30 s and the confirm dialog can stay open longer, so
/// the token comes from a fresh preview asked after the user confirmed. More matching rows than shown are confirmed
/// again before anything is deleted.
pub fn purge_confirm_fresh(agent: &dyn AgentApi, scope: PurgeScope, shown: usize) -> FreshPurge {
    match agent.purge_preview(scope) {
        Err(e) => FreshPurge::Done(Err(e)),
        Ok(reply) => {
            let rows = reply.rows.unwrap_or(0);
            if rows <= shown {
                FreshPurge::Done(agent.purge_confirm(&reply.confirm))
            } else {
                FreshPurge::More(rows)
            }
        }
    }
}

impl AgentErrors {
    /// Sweep 12 Dc3: the `unlock` answers that mean "no Hello and no password", after which the
    /// agent accepts `purge all DELETE` (store closed, Delete everything escape hatch).
    pub fn is_no_unlock_method(error: Option<&str>) -> bool {
        matches!(
            error,
            Some(Self::NO_PASSWORD)
                | Some(Self::HELLO_MISSING)
                | Some(Self::HELLO_NOT_CONFIGURED)
                | Some(Self::HELLO_DISABLED_BY_POLICY)
        )
    }
}

/// Confirm rounds before giving up (`ConfirmFreshAsync` asks at most three times).
pub const PURGE_CONFIRM_ROUNDS: u8 = 3;

/// Maps known agent server errors to WinUI `Resources.resw` text; unknown messages pass through verbatim.
pub fn friendly_server_error(error: Option<&str>) -> String {
    match error {
        Some(AgentErrors::NOT_FOUND) => "That item no longer exists.".to_string(),
        Some(AgentErrors::AUDIO_MODELS) => {
            "Audio transcription needs the speech models. Download them in Settings > Inference & Performance > Models."
                .to_string()
        }
        Some(AgentErrors::UNLOCK_CANCELLED) => "Unlock was cancelled.".to_string(),
        Some(AgentErrors::WRONG_PASSPHRASE) => "That passphrase is not correct.".to_string(),
        Some(AgentErrors::UNLOCK_REQUIRED) => "Unlock again to confirm, then retry.".to_string(),
        Some(AgentErrors::INVALID_TOKEN) => {
            "The confirmation expired. Start again.".to_string()
        }
        Some(AgentErrors::WRONG_PASSWORD) => "That password is not correct.".to_string(),
        Some(AgentErrors::NO_PASSWORD) => {
            "No unlock password is set. Set one in Settings > Privacy & Security > Security first.".to_string()
        }
        Some(AgentErrors::HELLO_MISSING) => {
            "Windows Hello is not available on this PC. Enter your unlock password instead."
                .to_string()
        }
        Some(AgentErrors::SETTINGS_UNREADABLE) => {
            "Settings cannot be saved because settings.json could not be read. Reset the settings from the banner at the top of the window, or fix the file and restart BetterRecall."
                .to_string()
        }
        Some(AgentErrors::PURGED_DURING) => {
            "Your history was purged while this ran, so nothing was saved or written.".to_string()
        }
        Some(AgentErrors::PASSWORD_RULE) => {
            "The password must be 6 to 256 characters.".to_string()
        }
        Some(AgentErrors::PASSWORD_IN_USE) => {
            "The password is in use. Switch the unlock method to Windows Hello before removing it."
                .to_string()
        }
        Some(AgentErrors::PASSPHRASE_RULE) => {
            "A new passphrase must be 8 to 1024 characters.".to_string()
        }
        Some(AgentErrors::PASSPHRASE_FIRST) => {
            "Set the passphrase first: with Windows Hello unlock, unlock with a new passphrase, then switch to Password."
                .to_string()
        }
        Some(AgentErrors::PASSPHRASE_NEEDED) => {
            "Enter your data-key passphrase to change key protection.".to_string()
        }
        Some(AgentErrors::PASSPHRASE_NEEDS_HELLO) => {
            "Passphrase key protection with Windows Hello unlock requires Windows Hello on this PC."
                .to_string()
        }
        Some(AgentErrors::AI_OFF) => {
            "Cloud describe is off. Turn it on in Settings > Inference & Performance > Cloud describe.".to_string()
        }
        Some(AgentErrors::NO_API_KEY) => {
            "No API key is set for this provider. Add one in Settings > Inference & Performance > Cloud describe."
                .to_string()
        }
        Some(AgentErrors::API_KEY_RULE) => {
            "That API key is not valid: no spaces, at most 4096 characters.".to_string()
        }
        Some(AgentErrors::NO_IMAGE) => "This capture has no image to describe.".to_string(),
        Some(AgentErrors::PROVIDER_UNREACHABLE) => {
            "The provider could not be reached. Check the endpoint and your connection.".to_string()
        }
        Some(AgentErrors::PROVIDER_TIMEOUT) => {
            "The provider did not answer in time.".to_string()
        }
        _ if AgentErrors::retry_after(error).is_some() => {
            let wait = AgentErrors::retry_after(error).unwrap_or(1);
            format!("Too many wrong tries. Try again in {wait} s.")
        }
        Some(AgentErrors::INTERNAL) | None => {
            "Something went wrong in the agent.".to_string()
        }
        _ if AgentErrors::invalid_key(error).is_some() => {
            let key = AgentErrors::invalid_key(error).unwrap_or_default();
            format!("Invalid value for {key}.")
        }
        Some(raw) => raw.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentError {
    pub kind: AgentErrorKind,
    pub message: String,
}

#[allow(dead_code)]
impl AgentError {
    pub fn locked() -> Self {
        Self {
            kind: AgentErrorKind::Locked,
            message: AgentErrors::STORE_LOCKED.to_string(),
        }
    }

    pub fn not_running() -> Self {
        Self {
            kind: AgentErrorKind::NotRunning,
            message: friendly_error_text(AgentErrorKind::NotRunning, None),
        }
    }

    pub fn not_trusted() -> Self {
        Self {
            kind: AgentErrorKind::NotTrusted,
            message: friendly_error_text(AgentErrorKind::NotTrusted, None),
        }
    }

    pub fn not_open() -> Self {
        Self {
            kind: AgentErrorKind::NotOpen,
            message: friendly_error_text(AgentErrorKind::NotOpen, None),
        }
    }

    pub fn protocol(msg: impl Into<String>) -> Self {
        Self {
            kind: AgentErrorKind::Protocol,
            message: msg.into(),
        }
    }

    pub fn server(msg: impl Into<String>) -> Self {
        Self {
            kind: AgentErrorKind::Server,
            message: msg.into(),
        }
    }

    pub fn from_wire(kind: AgentErrorKind, raw_error: Option<&str>) -> Self {
        Self {
            kind,
            message: friendly_error_text(kind, raw_error),
        }
    }
}

impl std::fmt::Display for AgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AgentError {}

/// Trait hiding the agent transport so `PipeAgent` and `MockAgent` share all views.
#[allow(dead_code)]
pub trait AgentApi: Send + Sync {
    fn is_live(&self) -> bool {
        false
    }
    fn connection_state(&self) -> AgentErrorKind {
        AgentErrorKind::None
    }
    fn has_status(&self) -> bool {
        true
    }
    fn server_pid(&self) -> i32 {
        0
    }
    fn password_fallback(&self) -> bool {
        false
    }
    fn is_agent_dead(&self) -> bool {
        false
    }
    fn ui_exe_dir(&self) -> Option<PathBuf> {
        None
    }

    fn now(&self) -> DateTime<Utc>;
    fn status(&self) -> AgentStatus;
    fn settings(&self) -> Settings;
    fn apply_settings(&self, next: Settings) -> Result<Settings, AgentError>;
    fn set_bool_setting(&self, key: &str, value: bool) -> Result<Settings, AgentError>;
    fn set_string_setting(&self, key: &str, value: String) -> Result<Settings, AgentError>;
    fn set_int_setting(&self, key: &str, value: i64) -> Result<Settings, AgentError>;

    fn refresh_status(&self) {}

    /// 0.4.4 item 7: the agent writes the logs bundle (`.tar.gz`, one Markdown file per
    /// component) to `path`, with `ui_text` as `ui.md`. Returns (bytes, log files). Blocking.
    fn export_logs(&self, _path: &str, _ui_text: &str) -> Result<(u64, usize), AgentError> {
        Err(AgentError::not_running())
    }
    fn refresh_settings(&self) -> Result<Settings, AgentError> {
        Ok(self.settings())
    }
    fn reload_settings(&self) -> Result<Settings, AgentError> {
        Ok(self.settings())
    }
    fn reset_settings(&self) -> Result<Settings, AgentError> {
        Ok(self.settings())
    }
    fn settings_effective(&self) -> Result<EffectiveSettingsReply, AgentError> {
        Ok(EffectiveSettingsReply {
            settings: self.settings(),
            sources: std::collections::HashMap::new(),
            active_mode: "normal".to_string(),
            on_battery: false,
            has_battery: false,
        })
    }
    fn performance_estimate(&self) -> Result<PerformanceEstimateReply, AgentError> {
        Ok(PerformanceEstimateReply::default())
    }
    fn refresh_password_status(&self) {}
    fn refresh_ai_status(&self) {}
    fn refresh_models_list(&self) {}
    /// `refresh_models_list` that reports why the list could not be read (Models page load error).
    fn try_refresh_models_list(&self) -> Result<ModelsList, AgentError> {
        self.refresh_models_list();
        Ok(self.models_list())
    }
    fn refresh_update_status(&self) {}

    fn pause(&self, seconds: Option<u32>) -> Result<(), AgentError>;
    fn resume(&self) -> Result<(), AgentError>;
    fn lock(&self) -> Result<(), AgentError>;
    fn unlock(&self, secret: Option<&str>) -> Result<DateTime<Utc>, AgentError>;
    /// Confirms user presence (Windows Hello when `secret` is `None`, or unlock password)
    /// before lowering privacy protection or consenting.
    fn confirm_presence(&self, secret: Option<&str>) -> Result<(), AgentError>;
    /// 0.4.3: `foreground`, `background` or `activity` for the UI relock timers (blocking; call
    /// it off the UI thread).
    fn ui_presence(&self, _presence: &'static str) {}
    fn consent(&self) -> Result<(), AgentError>;
    fn panic_flush(&self) -> Result<(), AgentError>;

    fn search(&self, query: &SearchQuery) -> Result<SearchResponse, AgentError>;
    fn get_capture(&self, id: &str) -> Result<CaptureDetail, AgentError>;
    fn thumb(&self, _id: &str, _width: i32) -> Result<Option<Vec<u8>>, AgentError> {
        Ok(None)
    }
    fn keyframe(&self, _id: &str) -> Result<Option<Vec<u8>>, AgentError> {
        Ok(None)
    }
    fn capture_info(&self, _id: &str) -> Result<Option<br_contracts::CaptureInfo>, AgentError> {
        Ok(None)
    }
    fn embedding_switch_estimate(
        &self,
        _family: &str,
    ) -> Result<Option<br_contracts::EmbeddingSwitchEstimate>, AgentError> {
        Ok(None)
    }

    fn timeline(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<CaptureMeta>, AgentError>;
    fn facets(
        &self,
        from: Option<DateTime<Utc>>,
        to: Option<DateTime<Utc>>,
    ) -> Result<FacetsReply, AgentError>;
    fn history(&self) -> Result<Vec<HistoryEntry>, AgentError>;
    fn history_add(&self, q: &str) -> Result<(), AgentError>;
    fn history_delete(&self, q: &str) -> Result<(), AgentError>;
    fn history_clear(&self) -> Result<(), AgentError>;

    fn purge_preview(&self, scope: PurgeScope) -> Result<PurgeConfirmReply, AgentError>;
    fn purge_confirm(&self, token: &str) -> Result<usize, AgentError>;
    fn export_captures(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        app: Option<&str>,
        jpeg: bool,
        dry_run: bool,
    ) -> Result<ExportResult, AgentError>;
    /// Export to a path the user picked, on its own connection, stopped by `ct` (Danger zone Export with Cancel).
    fn export_captures_to(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        app: Option<&str>,
        jpeg: bool,
        _path: &str,
        _ct: &CancelToken,
    ) -> Result<ExportResult, AgentError> {
        self.export_captures(from, to, app, jpeg, false)
    }
    fn purge_all(
        &self,
        secret: Option<&str>,
        wipe_locked: bool,
    ) -> Result<PurgeAllResult, AgentError>;

    fn describe_preview(&self, id: &str) -> Result<DescribePreview, AgentError>;
    fn describe_send(&self, token: &str) -> Result<DescribeResult, AgentError>;
    /// A4: the Describe dialog for `token` closed without Send (Cancel, Escape, lock, page left).
    /// The agent must drop the screenshot ticket; nothing is sent anywhere.
    fn describe_cancel(&self, _token: &str) {}

    fn replays(&self) -> Result<Vec<ReplayClip>, AgentError>;
    fn save_replay(&self) -> Result<ReplayClip, AgentError>;
    fn delete_replay(&self, id: &str) -> Result<(), AgentError>;
    fn replay_export(&self, id: &str, path: &str) -> Result<(), AgentError>;
    /// `replay_export` that `ct` stops (Replays Export / Play with Cancel).
    fn replay_export_ct(&self, id: &str, path: &str, _ct: &CancelToken) -> Result<(), AgentError> {
        self.replay_export(id, path)
    }

    fn audit(&self, limit: usize) -> Result<Vec<AuditEntry>, AgentError>;
    fn bench_last(&self) -> Result<Option<BenchReport>, AgentError>;
    fn bench_run(&self) -> Result<BenchReport, AgentError>;
    /// `bench_run` that `ct` stops (Bench page Cancel).
    fn bench_run_ct(&self, _ct: &CancelToken) -> Result<BenchReport, AgentError> {
        self.bench_run()
    }
    fn bench_inference(&self) -> Result<BenchResult, AgentError>;

    fn chats(&self) -> Result<Vec<ChatSummary>, AgentError>;
    fn chat_detail(&self, id: &str) -> Result<ChatDetail, AgentError>;
    fn chat_send(&self, chat_id: Option<&str>, text: &str) -> Result<ChatDetail, AgentError>;
    fn chat_send_stream(
        &self,
        chat_id: Option<&str>,
        text: &str,
        on_event: &(dyn Fn(ChatEvent) + Send + Sync),
        _ct: &CancelToken,
    ) -> Result<ChatDetail, AgentError> {
        let detail = self.chat_send(chat_id, text)?;
        on_event(ChatEvent {
            event_type: "done".to_string(),
            chat_id: Some(detail.chat.id.clone()),
            text: None,
            token: None,
            query: None,
            sources: None,
            items: None,
            share: None,
            code: None,
            retry_at: None,
            usage: None,
        });
        Ok(detail)
    }
    fn chat_approve_stream(
        &self,
        _token: &str,
        _remove: &[String],
        _on_event: &(dyn Fn(ChatEvent) + Send + Sync),
        _ct: &CancelToken,
    ) -> Result<ChatDetail, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn chat_deny_stream(
        &self,
        _token: &str,
        _on_event: &(dyn Fn(ChatEvent) + Send + Sync),
        _ct: &CancelToken,
    ) -> Result<ChatDetail, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn chat_rename(&self, id: &str, title: &str) -> Result<(), AgentError>;
    fn chat_delete(&self, id: &str) -> Result<(), AgentError>;
    fn chat_clear(&self) -> Result<(), AgentError>;

    fn password_status(&self) -> PasswordStatus;
    fn password_set(&self, current: Option<&str>, next: &str) -> Result<(), AgentError>;
    fn password_clear(&self, current: &str) -> Result<(), AgentError>;
    /// No Windows Hello and no password: sets the first password, makes it the unlock method
    /// and unlocks (lock screen, onboarding). `Ok(true)` when the store is now unlocked.
    fn password_setup(&self, _next: &str) -> Result<bool, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    /// Forgotten password: a new one after Windows Hello (`code` None) or the recovery code.
    /// `Ok(true)` when the store is now unlocked.
    fn password_reset(&self, _code: Option<&str>, _next: &str) -> Result<bool, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn verify_passphrase(&self, pass: &str) -> Result<(), AgentError>;
    /// Recovery code state (Settings > Privacy & Security > Security, keylost screen).
    fn recovery_status(&self) -> RecoveryStatus {
        RecoveryStatus::default()
    }
    /// Creates or replaces the recovery code; the code is returned once.
    fn recovery_create(&self) -> Result<String, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn recovery_remove(&self) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    /// Unlocks the data key with the recovery code (keylost screen).
    fn recovery_unlock(&self, _code: &str) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    /// Re-wraps the in-RAM data key to a new passphrase (TPM key at risk).
    fn passphrase_rescue(&self, _pass: &str) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    /// Dismisses a one-time notice warning (`key-protection-dpapi`).
    fn notice_dismiss(&self, _code: &str) {}
    /// Tries text recognition again now (Retry on the OCR warning banners, 0.4.3).
    fn ocr_retry(&self) -> Result<br_contracts::OcrRetry, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    /// 0.4.5: starts background re-OCR and re-embedding of older captures.
    fn reindex_start(&self) -> Result<ReindexStatus, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    /// 0.4.5: stops background re-OCR and re-embedding of older captures.
    fn reindex_stop(&self) -> Result<ReindexStatus, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    /// Programs with stored MCP "Always" approvals.
    fn mcp_approvals(&self) -> Result<Vec<McpStandingApproval>, AgentError> {
        Ok(Vec::new())
    }
    /// Removes every stored approval of one program; returns the rest.
    fn mcp_approval_remove(&self, _client: &str) -> Result<Vec<McpStandingApproval>, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    /// MCP capture pauses overlapping `[from, to]` (timeline gap marker, 0.4.2 item 7.4).
    fn pauses(
        &self,
        _from: DateTime<Utc>,
        _to: DateTime<Utc>,
    ) -> Result<Vec<br_contracts::PauseSpan>, AgentError> {
        Ok(Vec::new())
    }
    /// OS Integrity (0.4.2 item 1): last report with ignore state.
    fn os_integrity_state(&self) -> Result<br_contracts::OsIntegrityState, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    /// Runs every check now (can take seconds).
    fn os_integrity_run(&self) -> Result<br_contracts::OsIntegrityState, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn os_integrity_ignore(
        &self,
        _check: &str,
        _fingerprint: &str,
        _ignore: bool,
    ) -> Result<br_contracts::OsIntegrityState, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn os_integrity_ignore_all(&self) -> Result<br_contracts::OsIntegrityState, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn ai_status(&self) -> AiStatus;
    fn ai_set_key(&self, key: &str) -> Result<AiStatus, AgentError>;
    fn ai_clear_key(&self) -> Result<AiStatus, AgentError>;
    fn models_list(&self) -> ModelsList;
    fn models_download(&self, target: &str) -> Result<ModelsList, AgentError>;
    /// `models remove <id>` (0.4.3 Uninstall button).
    fn models_remove(&self, _id: &str) -> Result<ModelsList, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn models_download_stream(
        &self,
        target: &str,
        on_progress: &(dyn Fn(ModelsProgress) + Send + Sync),
        _ct: &CancelToken,
    ) -> Result<ModelsList, AgentError> {
        let list = self.models_download(target)?;
        on_progress(ModelsProgress {
            phase: "done".to_string(),
            done_bytes: 0,
            total_bytes: 0,
            file: None,
            error: None,
        });
        Ok(list)
    }
    fn update_status(&self) -> UpdateStatus;
    fn update_check(&self) -> Result<UpdateStatus, AgentError>;
    fn update_download_and_apply(
        &self,
        _on_progress: &(dyn Fn(UpdateProgress) + Send + Sync),
        _ct: &CancelToken,
    ) -> Result<UpdateStatus, AgentError> {
        Ok(self.update_status())
    }
}
