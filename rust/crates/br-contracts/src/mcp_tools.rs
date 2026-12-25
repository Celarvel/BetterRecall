// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! MCP tool catalog (plan 0.4.2 item 7.3): every tool with its group, default switch and approval
//! rule.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::bypass::BypassFeature;
use crate::json::utc_timestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpApproval {
    None,
    AskRead,
    Ask,
    AskImages,
    AskEveryCall,
}

impl McpApproval {
    pub const fn bypass_feature(self) -> Option<BypassFeature> {
        match self {
            Self::None => None,
            Self::AskImages => Some(BypassFeature::McpImages),
            Self::AskRead | Self::Ask | Self::AskEveryCall => Some(BypassFeature::Mcp),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpToolDef {
    pub name: &'static str,
    pub group: &'static str,
    pub title: &'static str,
    pub default_on: bool,
    pub approval: McpApproval,
    pub action: &'static str,
}

const fn t(
    name: &'static str,
    group: &'static str,
    title: &'static str,
    default_on: bool,
    approval: McpApproval,
    action: &'static str,
) -> McpToolDef {
    McpToolDef {
        name,
        group,
        title,
        default_on,
        approval,
        action,
    }
}

#[rustfmt::skip]
pub const MCP_TOOLS: &[McpToolDef] = &[
    t("search_history", "read", "Search history", true, McpApproval::AskRead, "search your history"),
    t("get_capture", "read", "Get one capture", true, McpApproval::AskRead, "read one capture"),
    t("recall_status", "read", "Status", true, McpApproval::None, "read BetterRecall's status"),
    t("app_timeline", "read", "App timeline", true, McpApproval::AskRead, "read which apps you used and when"),
    t("get_transcript", "read", "Audio transcript", true, McpApproval::AskRead, "read audio transcripts"),
    t("list_apps", "read", "Apps used", true, McpApproval::AskRead, "list the apps you used"),
    t("list_replays", "read", "Saved replays", true, McpApproval::AskRead, "list your saved replays"),
    t("capture_neighbors", "read", "Captures before and after", true, McpApproval::AskRead, "read the captures around one capture"),
    t("wiki", "read", "User guide", true, McpApproval::None, "read the user guide of BetterRecall"),
    t("get_images", "images", "Screenshots from a period", false, McpApproval::AskImages, "get screenshots from your history"),
    t("get_app_screenshot", "images", "Latest screenshot of an app", false, McpApproval::AskImages, "get a screenshot of an app from your history"),
    t("capture_app_now", "images", "Capture an app now", false, McpApproval::AskImages, "take a screenshot of an app now"),
    t("get_replay_frames", "images", "Frames from a replay", false, McpApproval::AskImages, "get frames from a saved replay"),
    t("save_replay", "actions", "Save instant replay", false, McpApproval::Ask, "save the instant replay"),
    t("pause_capture", "actions", "Pause capture", false, McpApproval::AskEveryCall, "pause capture"),
    t("resume_capture", "actions", "Resume capture", false, McpApproval::None, "resume capture"),
    t("lock", "actions", "Lock history", true, McpApproval::None, "lock your history"),
    t("change_settings", "settings", "Change settings", false, McpApproval::AskEveryCall, "change BetterRecall settings"),
    t("gate_docs", "gate", "Recall Gate rules reference", false, McpApproval::None, "read the Recall Gate rules reference"),
    t("gate_list", "gate", "List Recall Gate rules", false, McpApproval::None, "list your Recall Gate rules"),
    t("gate_get", "gate", "Read a Recall Gate rule", false, McpApproval::None, "read a Recall Gate rule"),
    t("gate_set", "gate", "Add or change a Recall Gate rule", false, McpApproval::AskEveryCall, "add or change a Recall Gate rule"),
    t("gate_delete", "gate", "Delete a Recall Gate rule", false, McpApproval::AskEveryCall, "delete a Recall Gate rule"),
    t("gate_run", "gate", "Run a Recall Gate rule", false, McpApproval::AskEveryCall, "run a Recall Gate rule"),
    t("gate_emit", "gate", "Send a message to Recall Gate", false, McpApproval::AskEveryCall, "send a message to Recall Gate"),
    t("gate_status", "gate", "Recall Gate status", false, McpApproval::None, "read Recall Gate status"),
    t("gate_history", "gate", "Recall Gate rule history", false, McpApproval::None, "read a Recall Gate rule's run history"),
];

pub fn mcp_tool(name: &str) -> Option<&'static McpToolDef> {
    MCP_TOOLS.iter().find(|d| d.name == name)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpToolsState {
    pub enabled: Vec<String>,
    pub full_images: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSpan {
    pub app: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub site: String,
    #[serde(with = "utc_timestamp")]
    pub from: DateTime<Utc>,
    #[serde(with = "utc_timestamp")]
    pub to: DateTime<Utc>,
    pub captures: u32,
    pub first_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUse {
    pub app: String,
    pub seconds: i64,
    #[serde(with = "utc_timestamp")]
    pub first: DateTime<Utc>,
    #[serde(with = "utc_timestamp")]
    pub last: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptLine {
    pub id: String,
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub source: String,
    pub duration_ms: i32,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpReplay {
    pub id: String,
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub duration_ms: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app: String,
}
