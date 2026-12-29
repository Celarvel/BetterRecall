// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Agent API abstraction (`AgentApi`) and deterministic in-process `MockAgent` ported from
//! `src/BetterRecall.UI/Logic/Mock/MockAgent.cs` and `MockBench.cs`.

#[cfg(any(test, mock_agent))]
mod access;
#[cfg(any(test, mock_agent))]
pub mod agent;
pub mod types;

#[cfg(any(test, mock_agent))]
pub use agent::{MockAgent, MockOptions};
pub use types::*;

use std::path::PathBuf;

use br_contracts::bypass::{BypassFeature, BypassState, ProgramAsk};
use br_contracts::{ChatEvent, ModelsProgress, UpdateProgress};
use br_core::{CancelToken, CommandProcessor};
use chrono::{DateTime, Utc};

use crate::i18n::{tr, trf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentErrorKind {
    None,
    NotRunning,
    NotTrusted,
    Busy,
    Locked,
    NotOpen,
    Server,
    Protocol,
}

pub struct AgentErrors;

impl AgentErrors {
    pub const STORE_LOCKED: &'static str = CommandProcessor::ERR_LOCKED;
    pub const STORE_NOT_OPEN: &'static str = CommandProcessor::ERR_NOT_OPEN;
    pub const UNLOCK_CANCELLED: &'static str = CommandProcessor::ERR_UNLOCK_CANCELLED;
    pub const WRONG_PASSPHRASE: &'static str = CommandProcessor::ERR_WRONG_PASSPHRASE;
    pub const UNLOCK_REQUIRED: &'static str = CommandProcessor::ERR_UNLOCK_REQUIRED;
    pub const PRESENCE_REQUIRED: &'static str = CommandProcessor::ERR_PRESENCE_REQUIRED;
    pub const GATE_PRESENCE_REQUIRED: &'static str = "Confirm presence first.";
    pub const AUDIO_MODELS: &'static str = CommandProcessor::ERR_AUDIO_MODELS;
    pub const NOT_FOUND: &'static str = CommandProcessor::ERR_NOT_FOUND;
    pub const INVALID_TOKEN: &'static str = CommandProcessor::ERR_TOKEN;
    pub const INTERNAL: &'static str = CommandProcessor::ERR_INTERNAL;
    pub const WRONG_PASSWORD: &'static str = CommandProcessor::ERR_WRONG_PASSWORD;
    pub const NO_PASSWORD: &'static str = CommandProcessor::ERR_NO_PASSWORD;
    pub const HELLO_NOT_CONFIGURED: &'static str = CommandProcessor::ERR_HELLO_NOT_CONFIGURED;
    pub const HELLO_DISABLED_BY_POLICY: &'static str = CommandProcessor::ERR_HELLO_DISABLED_BY_POLICY;
    pub const HELLO_MISSING: &'static str = CommandProcessor::ERR_HELLO_MISSING;
    pub const WRONG_RECOVERY_CODE: &'static str = CommandProcessor::ERR_WRONG_RECOVERY_CODE;
    pub const EARLIER_RECOVERY_CODE: &'static str = CommandProcessor::ERR_EARLIER_RECOVERY_CODE;
    pub const KEY_FILE_WRITE: &'static str = CommandProcessor::ERR_KEY_FILE_WRITE;
    pub const RECOVERY_BUSY: &'static str = CommandProcessor::ERR_RECOVERY_BUSY;
    pub const REPLAY_DRIVE_FULL: &'static str = CommandProcessor::ERR_REPLAY_DRIVE_FULL;
    pub const SETTINGS_WRITE: &'static str = br_core::SettingsStore::ERR_WRITE;
    pub const SETTINGS_WRITE_FULL: &'static str = br_core::SettingsStore::ERR_WRITE_FULL;
    pub const DRIVE_FULL: &'static str = CommandProcessor::ERR_DRIVE_FULL;
    pub const PURGED_DURING: &'static str = CommandProcessor::ERR_PURGED_DURING;
    pub const SETTINGS_UNREADABLE: &'static str = br_core::SettingsStore::ERR_UNREADABLE;
    pub const PASSWORD_RULE: &'static str = CommandProcessor::ERR_PASSWORD_RULE;
    pub const PASSWORD_IN_USE: &'static str = CommandProcessor::ERR_PASSWORD_IN_USE;
    pub const PASSPHRASE_RULE: &'static str = CommandProcessor::ERR_PASSPHRASE_RULE;
    pub const PASSPHRASE_FIRST: &'static str = CommandProcessor::ERR_PASSPHRASE_FIRST;
    pub const PASSPHRASE_NEEDED: &'static str = CommandProcessor::ERR_PASSPHRASE_NEEDED;
    pub const PASSPHRASE_NEEDS_HELLO: &'static str = CommandProcessor::ERR_PASSPHRASE_NEEDS_HELLO;
    pub const AI_OFF: &'static str = CommandProcessor::ERR_AI_OFF;
    pub const NO_API_KEY: &'static str = CommandProcessor::ERR_NO_API_KEY;
    pub const API_KEY_RULE: &'static str = CommandProcessor::ERR_API_KEY_RULE;
    pub const NO_IMAGE: &'static str = CommandProcessor::ERR_NO_IMAGE;
    pub const PROVIDER_UNREACHABLE: &'static str = CommandProcessor::ERR_PROVIDER_UNREACHABLE;
    pub const PROVIDER_TIMEOUT: &'static str = CommandProcessor::ERR_PROVIDER_TIMEOUT;
    pub const PURGE_PENDING: &'static str =
        "Not everything is deleted yet. BetterRecall deletes the rest as soon as it can.";

    pub fn is_presence_required(error: &str) -> bool {
        error.starts_with(Self::PRESENCE_REQUIRED)
            || error.starts_with(Self::GATE_PRESENCE_REQUIRED)
    }

    pub fn is_rules_changed(error: &str) -> bool {
        error == br_core::ERR_RULES_CHANGED
    }

    pub fn invalid_key(error: Option<&str>) -> Option<&str> {
        let e = error?;
        let key = e.strip_prefix("Invalid ")?.strip_suffix('.')?;
        if key.is_empty() || key.contains(' ') || key == "JSON" || key == "or expired token" {
            None
        } else {
            Some(key)
        }
    }

    pub fn retry_after(error: Option<&str>) -> Option<i32> {
        let e = error?;
        let rest = e.strip_prefix(CommandProcessor::ERR_TOO_MANY_PREFIX)?;
        let num = rest.strip_suffix(" s.")?;
        num.parse::<i32>().ok()
    }
}

pub fn friendly_error_text(kind: AgentErrorKind, error: Option<&str>) -> String {
    match kind {
        AgentErrorKind::NotRunning => tr("BetterRecall is not running").to_string(),
        AgentErrorKind::NotTrusted => tr("BetterRecall is not trusted").to_string(),
        AgentErrorKind::Busy => tr("BetterRecall is busy. Try again in a moment.").to_string(),
        AgentErrorKind::Locked => tr("BetterRecall is currently locked.").to_string(),
        AgentErrorKind::NotOpen => {
            tr("Your history cannot be shown because the store is not open. The banner says why.")
                .to_string()
        }
        AgentErrorKind::Protocol => {
            tr("The agent sent a response this version cannot read.").to_string()
        }
        AgentErrorKind::None | AgentErrorKind::Server => friendly_server_error(error),
    }
}

#[derive(Debug)]
pub enum FreshPurge {
    Done(Result<usize, AgentError>),
    More(usize),
}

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

pub fn effective_unlock_mode(agent: &dyn AgentApi) -> EffectiveUnlockMode {
    let st = agent.status();
    if st.unlock_needs.eq_ignore_ascii_case("newpassphrase") {
        return EffectiveUnlockMode::NewPassphrase;
    }
    if agent.password_fallback() {
        return EffectiveUnlockMode::Password;
    }

    let settings = agent.settings();
    let pw = agent.password_status();

    if st.unlock_needs.eq_ignore_ascii_case("passphrase") {
        return EffectiveUnlockMode::Passphrase;
    }
    if st.unlock_needs.eq_ignore_ascii_case("password") {
        return EffectiveUnlockMode::Password;
    }
    if st.unlock_needs.eq_ignore_ascii_case("hello") {
        if !pw.hello_available && pw.set {
            return EffectiveUnlockMode::Password;
        }
        return EffectiveUnlockMode::Hello;
    }

    if st.pause_reason.as_deref() == Some("keylocked") {
        return EffectiveUnlockMode::Passphrase;
    }

    if settings
        .security
        .unlock_method
        .eq_ignore_ascii_case("password")
    {
        return EffectiveUnlockMode::Password;
    }

    if settings
        .security
        .key_protection
        .eq_ignore_ascii_case("passphrase")
    {
        return EffectiveUnlockMode::Passphrase;
    }

    if settings
        .security
        .unlock_method
        .eq_ignore_ascii_case("password")
        || (!pw.hello_available && pw.set)
    {
        return EffectiveUnlockMode::Password;
    }

    EffectiveUnlockMode::Hello
}

impl AgentErrors {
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

pub const PURGE_CONFIRM_ROUNDS: u8 = 3;

pub fn friendly_server_error(error: Option<&str>) -> String {
    match error {
        Some(AgentErrors::NOT_FOUND) => tr("That item no longer exists.").to_string(),
        Some(AgentErrors::AUDIO_MODELS) => {
            tr("Audio transcription needs the speech models. Download them in Settings > Inference & Performance > Models.")
                .to_string()
        }
        Some(AgentErrors::UNLOCK_CANCELLED) => tr("Unlock was cancelled.").to_string(),
        Some(AgentErrors::WRONG_PASSPHRASE) => tr("That passphrase is not correct.").to_string(),
        Some(AgentErrors::UNLOCK_REQUIRED) => tr("Unlock again to confirm, then retry.").to_string(),
        Some(AgentErrors::INVALID_TOKEN) => {
            tr("The confirmation expired. Start again.").to_string()
        }
        Some(AgentErrors::WRONG_PASSWORD) => tr("That password is not correct.").to_string(),
        Some(AgentErrors::NO_PASSWORD) => {
            tr("No unlock password is set. Set one in Settings > Privacy & Security > Security first.").to_string()
        }
        Some(AgentErrors::HELLO_MISSING) => {
            tr("Windows Hello is not available on this PC. Enter your unlock password instead.")
                .to_string()
        }
        Some(AgentErrors::SETTINGS_UNREADABLE) => {
            tr("Settings cannot be saved because settings.json could not be read. Reset the settings from the banner at the top of the window, or fix the file and restart BetterRecall.")
                .to_string()
        }
        Some(AgentErrors::WRONG_RECOVERY_CODE) => tr("Wrong recovery code.").to_string(),
        Some(AgentErrors::EARLIER_RECOVERY_CODE) => {
            tr("This code belongs to an earlier history.").to_string()
        }
        Some(AgentErrors::KEY_FILE_WRITE) => tr("The key file could not be written.").to_string(),
        Some(AgentErrors::RECOVERY_BUSY) => {
            tr("A file of your history is in use. Try again.").to_string()
        }
        Some(AgentErrors::REPLAY_DRIVE_FULL) => {
            tr("The drive is full, so the replay was not saved. Free up some space, then try again.").to_string()
        }
        Some(AgentErrors::SETTINGS_WRITE) => {
            tr("The change was not saved because the settings file could not be written.").to_string()
        }
        Some(AgentErrors::SETTINGS_WRITE_FULL) => {
            tr("The change was not saved because the drive is full. Free up some space, then try again.").to_string()
        }
        Some(AgentErrors::DRIVE_FULL) => {
            tr("The drive you are exporting to is full. Nothing was exported.").to_string()
        }
        Some(AgentErrors::PURGED_DURING) => {
            tr("Your history was purged while this ran, so nothing was saved or written.").to_string()
        }
        Some(AgentErrors::PASSWORD_RULE) => {
            tr("The password must be 6 to 256 characters.").to_string()
        }
        Some(AgentErrors::PASSWORD_IN_USE) => {
            tr("The password is in use. Switch the unlock method to Windows Hello before removing it.")
                .to_string()
        }
        Some(AgentErrors::PASSPHRASE_RULE) => {
            tr("A new passphrase must be 8 to 1024 characters.").to_string()
        }
        Some(AgentErrors::PASSPHRASE_FIRST) => {
            tr("Set the passphrase first: with Windows Hello unlock, unlock with a new passphrase, then switch to Password.")
                .to_string()
        }
        Some(AgentErrors::PASSPHRASE_NEEDED) => {
            tr("Enter your data-key passphrase to change key protection.").to_string()
        }
        Some(AgentErrors::PASSPHRASE_NEEDS_HELLO) => {
            tr("Passphrase key protection with Windows Hello unlock requires Windows Hello on this PC.")
                .to_string()
        }
        Some(AgentErrors::AI_OFF) => {
            tr("AI Features is off. Turn it on in Settings > Inference & Performance > AI Features.").to_string()
        }
        Some(AgentErrors::NO_API_KEY) => {
            tr("No API key is set for this provider. Add one in Settings > Inference & Performance > AI Features.")
                .to_string()
        }
        Some(AgentErrors::API_KEY_RULE) => {
            tr("That API key is not valid: no spaces, at most 4096 characters.").to_string()
        }
        Some(AgentErrors::NO_IMAGE) => tr("This capture has no image to describe.").to_string(),
        Some(AgentErrors::PROVIDER_UNREACHABLE) => {
            tr("The provider could not be reached. Check the endpoint and your connection.").to_string()
        }
        Some(AgentErrors::PURGE_PENDING) => {
            tr("Not everything is deleted yet. BetterRecall deletes the rest as soon as it can.").to_string()
        }
        Some(AgentErrors::PROVIDER_TIMEOUT) => {
            tr("The provider did not answer in time.").to_string()
        }
        Some("This question is over.") => tr("This question is over.").to_string(),
        Some("That program is not in the list any more.") => {
            tr("That program is not in the list any more.").to_string()
        }
        Some(CommandProcessor::ERR_BYPASS_END_NOT_SAVED) => {
            tr("Bypass permissions is off, but this could not be saved. BetterRecall keeps trying.").to_string()
        }
        Some(CommandProcessor::ERR_NOT_LASTING) => {
            tr("BetterRecall cannot recognize this program later, so it cannot always be allowed. Choose Ask again now, then allow it for 15 minutes when BetterRecall asks.").to_string()
        }
        Some(CommandProcessor::ERR_NO_METHOD) => {
            tr("This needs Windows Hello or an unlock password.").to_string()
        }
        _ if AgentErrors::retry_after(error).is_some() => {
            let wait = AgentErrors::retry_after(error).unwrap_or(1);
            trf("Too many wrong tries. Try again in {0} s.", &[&wait])
        }
        Some(AgentErrors::INTERNAL) | None => {
            tr("Something went wrong in the agent.").to_string()
        }
        _ if AgentErrors::invalid_key(error).is_some() => {
            let key = AgentErrors::invalid_key(error).unwrap_or_default();
            trf("Invalid value for {0}.", &[&key])
        }
        Some(raw) => crate::agent_text::agent_text(raw),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentError {
    pub kind: AgentErrorKind,
    pub message: String,
}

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

#[derive(Clone)]
pub enum BackupCall {
    Status,
    SetPassword(String),
    CheckPassword(String),
    RemovePassword,
    Folder(String),
    Every(i32),
    Now(String),
    Cancel,
    Restore { path: String, password: String },
    Undo(String),
    Forget,
    PasswordNoted,
    RulesNoted,
    RecoveryNoted,
    Seen,
    Restart,
}

impl BackupCall {
    pub fn line(&self) -> String {
        let with = |sub: &str, v: serde_json::Value| format!("backup {sub} {v}");
        match self {
            Self::Status => "backup".to_string(),
            Self::SetPassword(p) => with("password", serde_json::json!({ "password": p })),
            Self::CheckPassword(p) => with("check-password", serde_json::json!({ "password": p })),
            Self::RemovePassword => "backup password-remove".to_string(),
            Self::Folder(f) => with("folder", serde_json::json!({ "folder": f })),
            Self::Every(d) => format!("backup every {d}"),
            Self::Now(p) => with("now", serde_json::json!({ "password": p })),
            Self::Cancel => "backup cancel".to_string(),
            Self::Restore { path, password } => with("restore", serde_json::json!({ "path": path, "password": password })),
            Self::Undo(p) if p.is_empty() => "backup undo".to_string(),
            Self::Undo(p) => with("undo", serde_json::json!({ "passphrase": p })),
            Self::Forget => "backup forget".to_string(),
            Self::PasswordNoted => "backup password-noted".to_string(),
            Self::RulesNoted => "backup rules-noted".to_string(),
            Self::RecoveryNoted => "backup recovery-noted".to_string(),
            Self::Seen => "backup seen".to_string(),
            Self::Restart => "backup restart".to_string(),
        }
    }
}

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
    fn status_known(&self) -> bool {
        true
    }

    fn settings_known(&self) -> bool {
        true
    }
    fn apply_settings(&self, next: Settings) -> Result<Settings, AgentError>;
    fn set_bool_setting(&self, key: &str, value: bool) -> Result<Settings, AgentError>;
    fn set_string_setting(&self, key: &str, value: String) -> Result<Settings, AgentError>;
    fn set_int_setting(&self, key: &str, value: i64) -> Result<Settings, AgentError>;

    fn refresh_status(&self) {}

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
    fn try_refresh_models_list(&self) -> Result<ModelsList, AgentError> {
        self.refresh_models_list();
        Ok(self.models_list())
    }
    fn refresh_update_status(&self) {}

    fn pause(&self, seconds: Option<u32>) -> Result<(), AgentError>;
    fn resume(&self) -> Result<(), AgentError>;
    fn lock(&self) -> Result<(), AgentError>;
    fn unlock(&self, secret: Option<&str>) -> Result<DateTime<Utc>, AgentError>;
    fn confirm_presence(&self, secret: Option<&str>) -> Result<(), AgentError>;
    fn confirm_presence_until(&self, secret: Option<&str>, _ct: &br_core::CancelToken) -> Result<(), AgentError> {
        self.confirm_presence(secret)
    }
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

    fn timeline_days(&self, starts: &[DateTime<Utc>]) -> Result<Vec<i64>, AgentError>;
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
    fn embed_words(&self, _text: &str) -> Result<br_contracts::EmbedWordsReply, AgentError> {
        Ok(br_contracts::EmbedWordsReply::default())
    }
    fn history_add(&self, q: &str) -> Result<(), AgentError>;
    fn history_delete(&self, q: &str) -> Result<(), AgentError>;
    fn history_clear(&self) -> Result<(), AgentError>;

    fn purge_preview(&self, scope: PurgeScope) -> Result<PurgeConfirmReply, AgentError>;
    fn purge_confirm(&self, token: &str) -> Result<usize, AgentError>;
    fn export_preview(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        app: Option<&str>,
        jpeg: bool,
    ) -> Result<ExportResult, AgentError>;
    fn export_captures_to(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        app: Option<&str>,
        jpeg: bool,
        _path: &str,
        _ct: &CancelToken,
    ) -> Result<ExportResult, AgentError> {
        self.export_preview(from, to, app, jpeg)
    }
    fn purge_all(
        &self,
        secret: Option<&str>,
        wipe_locked: bool,
    ) -> Result<PurgeAllResult, AgentError>;

    fn describe_preview(&self, id: &str) -> Result<DescribePreview, AgentError>;
    fn describe_send(&self, token: &str) -> Result<DescribeResult, AgentError>;
    fn describe_cancel(&self, _token: &str) {}

    fn replays(&self) -> Result<Vec<ReplayClip>, AgentError>;
    fn save_replay(&self) -> Result<ReplayClip, AgentError>;
    fn delete_replay(&self, id: &str) -> Result<(), AgentError>;
    fn replay_part(&self, _id: &str, _offset: u64) -> Result<br_contracts::ReplayPart, AgentError> {
        Err(AgentError { kind: AgentErrorKind::Server, message: String::new() })
    }
    fn replay_export(&self, id: &str, path: &str) -> Result<(), AgentError>;
    fn replay_export_ct(&self, id: &str, path: &str, _ct: &CancelToken) -> Result<(), AgentError> {
        self.replay_export(id, path)
    }

    fn audit(&self, limit: usize) -> Result<Vec<AuditEntry>, AgentError>;
    fn bench_last(&self) -> Result<Option<BenchReport>, AgentError>;
    fn bench_run(&self) -> Result<BenchReport, AgentError>;
    fn bench_run_ct(&self, _ct: &CancelToken) -> Result<BenchReport, AgentError> {
        self.bench_run()
    }
    fn bench_cancel(&self) {}
    fn bench_remember(&self, _undo: serde_json::Value) -> Result<(), AgentError> {
        Ok(())
    }
    fn bench_undo(&self) -> Result<(), AgentError> {
        Ok(())
    }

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
            step: None,
            ms: None,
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
    fn chat_bypass(&self, id: Option<&str>, on: bool) -> Result<String, AgentError>;
    fn chat_delete(&self, id: &str) -> Result<(), AgentError>;
    fn chat_clear(&self) -> Result<(), AgentError>;

    fn password_status(&self) -> PasswordStatus;
    fn password_status_now(&self) -> PasswordStatus {
        self.password_status()
    }
    fn password_set(&self, current: Option<&str>, next: &str) -> Result<(), AgentError>;
    fn password_clear(&self, current: &str) -> Result<(), AgentError>;
    fn password_setup(&self, _next: &str) -> Result<bool, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn password_reset(&self, _code: Option<&str>, _next: &str) -> Result<bool, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn verify_passphrase(&self, pass: &str, key_protection: &str) -> Result<(), AgentError>;
    fn recovery_status(&self) -> RecoveryStatus {
        RecoveryStatus::default()
    }
    fn recovery_status_checked(&self) -> Option<RecoveryStatus> {
        Some(self.recovery_status())
    }
    fn recovery_create(&self) -> Result<String, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn recovery_remove(&self) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn recovery_unlock(&self, _code: &str) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn passphrase_rescue(&self, _pass: &str) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn retry_amd(&self) -> Result<(), AgentError> {
        Ok(())
    }
    fn model_measurements(&self) -> Result<br_contracts::ModelMeasurements, AgentError> {
        Ok(br_contracts::ModelMeasurements::default())
    }
    fn check_hardware_again(&self) -> Result<(), AgentError> {
        Ok(())
    }
    fn notice_dismiss(&self, _code: &str) {}
    fn capture_recheck(&self) -> Result<br_contracts::CaptureRecheck, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn ocr_retry(&self) -> Result<br_contracts::OcrRetry, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn reindex_start(&self) -> Result<ReindexStatus, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn reindex_stop(&self) -> Result<ReindexStatus, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn mcp_approvals(&self) -> Result<Vec<McpStandingApproval>, AgentError> {
        Ok(Vec::new())
    }
    fn mcp_approval_remove(&self, _client: &str) -> Result<Vec<McpStandingApproval>, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn mcp_temporary(&self) -> Result<Vec<McpTemporaryApproval>, AgentError> {
        Ok(Vec::new())
    }
    fn mcp_approval_end(&self, _id: &str) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn bypass_state(&self) -> Result<BypassState, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn bypass_on(&self, _features: &[BypassFeature], _minutes: i64, _long_confirmed: bool) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn bypass_off(&self, _features: &[BypassFeature]) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn bypass_end(&self, _program: &str) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn program_ask(&self, _id: &str) -> Result<ProgramAsk, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn program_ask_answer(&self, _id: &str, _allow: bool) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn read_access(&self) -> Result<ReadAccessState, AgentError> {
        Ok(ReadAccessState::default())
    }
    fn read_access_change(&self, _change: ReadAccessChange, _id: &str) -> Result<ReadAccessState, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn read_access_resume(&self) -> Result<ReadAccessState, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn pauses(
        &self,
        _from: DateTime<Utc>,
        _to: DateTime<Utc>,
    ) -> Result<Vec<br_contracts::PauseSpan>, AgentError> {
        Ok(Vec::new())
    }
    fn backup(&self, _call: &BackupCall) -> Result<br_contracts::backup::BackupStatus, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn backup_read(&self, _path: &str, _password: &str) -> Result<br_contracts::backup::BackupInfo, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn os_integrity_state(&self) -> Result<br_contracts::OsIntegrityState, AgentError> {
        Err(AgentError::server("Not supported."))
    }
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
    fn gate_list(&self) -> Result<GateListReply, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_get(&self) -> Result<String, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_export(&self) -> Result<String, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_set(&self, _toml: &str, _base: Option<&str>) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_run(&self, _rule: &str, _dry: bool) -> Result<u64, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_enable(&self, _rule: &str, _on: bool) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_while_locked(&self, _rule: &str, _on: bool) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_history(&self, _rule: &str) -> Result<Vec<GateRunRecord>, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_rejected(&self) -> Result<GateRejectedReply, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_accept_rejected(&self, _name: &str) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_discard_rejected(&self, _name: &str) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_edit_begin(&self) -> Result<GateEditBeginReply, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_edit_apply(&self, _nonce: &str) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_edit_cancel(&self, _nonce: &str) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_callers(&self) -> Result<GateCallersReply, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn gate_caller_answer(&self, _id: &str, _answer: GateCallerAnswer) -> Result<(), AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn ai_status(&self) -> AiStatus;
    fn ai_set_key(&self, key: &str) -> Result<AiStatus, AgentError>;
    fn ai_clear_key(&self) -> Result<AiStatus, AgentError>;
    fn ai_probe(&self, _target: &str, _key: Option<&str>) -> Result<LocalAiProbe, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn ai_detect(&self) -> Result<Vec<LocalAiFound>, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn ai_ruleassist_preview(&self, _req: &serde_json::Value) -> Result<RuleAssistPreview, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn ai_ruleassist_send(&self, _req: &serde_json::Value, _ct: &CancelToken) -> Result<RuleAssistAnswer, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn ai_ruleassist_result(&self, _name: &str, _accepted: bool) -> Result<(), AgentError> {
        Ok(())
    }
    fn integration_secrets(&self) -> Result<Vec<String>, AgentError> {
        Ok(Vec::new())
    }
    fn set_integration_secret(&self, _name: &str, _value: &str) -> Result<Vec<String>, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn clear_integration_secret(&self, _name: &str) -> Result<Vec<String>, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn local_api_state(&self) -> Result<LocalApiState, AgentError> {
        Ok(LocalApiState::default())
    }
    fn local_api_new_token(&self) -> Result<LocalApiState, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn models_list(&self) -> ModelsList;
    fn models_download(&self, target: &str) -> Result<ModelsList, AgentError>;
    fn models_remove(&self, _id: &str) -> Result<ModelsList, AgentError> {
        Err(AgentError::server("Not supported."))
    }
    fn models_cancel(&self) -> Result<ModelsList, AgentError> {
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
