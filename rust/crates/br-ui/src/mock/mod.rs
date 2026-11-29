// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Agent API abstraction (`AgentApi`) and deterministic in-process `MockAgent` ported from
//! `src/BetterRecall.UI/Logic/Mock/MockAgent.cs` and `MockBench.cs`.

pub mod agent;
pub mod types;

pub use agent::{MockAgent, MockOptions, effective_unlock_mode, render_fallback_bgra};
pub use types::*;

use chrono::{DateTime, Utc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentErrorKind {
    Locked,
    Server,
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
            message: "Store is locked.".to_string(),
        }
    }

    pub fn server(msg: impl Into<String>) -> Self {
        Self {
            kind: AgentErrorKind::Server,
            message: msg.into(),
        }
    }
}

impl std::fmt::Display for AgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AgentError {}

/// Trait hiding the agent transport so a real named-pipe client can replace `MockAgent` later.
#[allow(dead_code)]
pub trait AgentApi: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
    fn status(&self) -> AgentStatus;
    fn settings(&self) -> Settings;
    fn apply_settings(&self, next: Settings) -> Result<Settings, AgentError>;
    fn set_bool_setting(&self, key: &str, value: bool) -> Result<Settings, AgentError>;
    fn set_string_setting(&self, key: &str, value: String) -> Result<Settings, AgentError>;
    fn set_int_setting(&self, key: &str, value: i64) -> Result<Settings, AgentError>;

    fn pause(&self, seconds: Option<u32>) -> Result<(), AgentError>;
    fn resume(&self) -> Result<(), AgentError>;
    fn lock(&self) -> Result<(), AgentError>;
    fn unlock(&self, secret: Option<&str>) -> Result<DateTime<Utc>, AgentError>;
    fn consent(&self) -> Result<(), AgentError>;
    fn panic_flush(&self) -> Result<(), AgentError>;

    fn search(&self, query: &SearchQuery) -> Result<SearchResponse, AgentError>;
    fn get_capture(&self, id: &str) -> Result<CaptureDetail, AgentError>;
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
    fn purge_all(
        &self,
        secret: Option<&str>,
        wipe_locked: bool,
    ) -> Result<PurgeAllResult, AgentError>;

    fn describe_preview(&self, id: &str) -> Result<DescribePreview, AgentError>;
    fn describe_send(&self, token: &str) -> Result<DescribeResult, AgentError>;

    fn replays(&self) -> Result<Vec<ReplayClip>, AgentError>;
    fn save_replay(&self) -> Result<ReplayClip, AgentError>;
    fn delete_replay(&self, id: &str) -> Result<(), AgentError>;
    fn replay_export(&self, id: &str, path: &str) -> Result<(), AgentError>;

    fn audit(&self, limit: usize) -> Result<Vec<AuditEntry>, AgentError>;
    fn bench_last(&self) -> Result<Option<BenchReport>, AgentError>;
    fn bench_run(&self) -> Result<BenchReport, AgentError>;
    fn bench_inference(&self) -> Result<BenchResult, AgentError>;

    fn chats(&self) -> Result<Vec<ChatSummary>, AgentError>;
    fn chat_detail(&self, id: &str) -> Result<ChatDetail, AgentError>;
    fn chat_send(&self, chat_id: Option<&str>, text: &str) -> Result<ChatDetail, AgentError>;
    fn chat_rename(&self, id: &str, title: &str) -> Result<(), AgentError>;
    fn chat_delete(&self, id: &str) -> Result<(), AgentError>;
    fn chat_clear(&self) -> Result<(), AgentError>;

    fn password_status(&self) -> PasswordStatus;
    fn password_set(&self, current: Option<&str>, next: &str) -> Result<(), AgentError>;
    fn password_clear(&self, current: &str) -> Result<(), AgentError>;
    fn verify_passphrase(&self, pass: &str) -> Result<(), AgentError>;
    fn ai_status(&self) -> AiStatus;
    fn ai_set_key(&self, key: &str) -> Result<AiStatus, AgentError>;
    fn ai_clear_key(&self) -> Result<AiStatus, AgentError>;
    fn models_list(&self) -> ModelsList;
    fn models_download(&self, target: &str) -> Result<ModelsList, AgentError>;
    fn update_status(&self) -> UpdateStatus;
    fn update_check(&self) -> Result<UpdateStatus, AgentError>;
}
