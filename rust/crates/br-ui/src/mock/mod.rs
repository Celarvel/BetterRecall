// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Agent API abstraction (`AgentApi`) and deterministic in-process `MockAgent` ported from
//! `src/BetterRecall.UI/Logic/Mock/MockAgent.cs` and `MockBench.cs`.

pub mod agent;
pub mod types;

pub use agent::{MockAgent, MockOptions};
pub use types::*;

use chrono::{DateTime, Utc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentErrorKind {
    None,
    NotRunning,
    NotTrusted,
    Locked,
    NotOpen,
    Protocol,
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
    fn status(&self) -> AgentStatus;
    fn settings(&self) -> Settings;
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

    fn replays(&self) -> Result<Vec<ReplayClip>, AgentError>;
    fn save_replay(&self) -> Result<ReplayClip, AgentError>;
    fn delete_replay(&self, id: &str) -> Result<(), AgentError>;

    fn audit(&self, limit: usize) -> Result<Vec<AuditEntry>, AgentError>;
    fn bench_last(&self) -> Result<Option<BenchReport>, AgentError>;
    fn bench_inference(&self) -> Result<BenchResult, AgentError>;

    fn chats(&self) -> Result<Vec<ChatSummary>, AgentError>;
    fn chat_detail(&self, id: &str) -> Result<ChatDetail, AgentError>;

    fn password_status(&self) -> PasswordStatus;
    fn ai_status(&self) -> AiStatus;
    fn models_list(&self) -> ModelsList;
    fn update_status(&self) -> UpdateStatus;
}
