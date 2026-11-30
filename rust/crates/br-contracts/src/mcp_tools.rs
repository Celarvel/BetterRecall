// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! MCP tool catalog (plan 0.4.2 item 7.3): every tool with its group, default switch and approval
//! rule. Shared by the agent (gate), the MCP server (`tools/list`) and the UI (Tools expander).

/// When a tool call needs the user's approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpApproval {
    /// Runs without a prompt.
    None,
    /// Read and action tools: Allow once, Always for this client, Deny. Bypass Permissions skips it.
    Ask,
    /// Image tools: Allow once, Allow for 15 minutes, Deny. Always asks, even with Bypass on.
    AskImages,
    /// `pause_capture`, `change_settings`: Allow once, Deny, every call, even with Bypass on.
    AskEveryCall,
}

impl McpApproval {
    /// Bypass Permissions may skip this prompt.
    pub const fn bypassable(self) -> bool {
        matches!(self, Self::Ask)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpToolDef {
    pub name: &'static str,
    /// `read` | `images` | `actions` | `settings`.
    pub group: &'static str,
    /// Short label for the Tools expander.
    pub title: &'static str,
    pub default_on: bool,
    pub approval: McpApproval,
    /// What the prompt says the client wants to do ("<client> wants to <action>").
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
    t("search_history", "read", "Search history", true, McpApproval::None, "search your history"),
    t("get_capture", "read", "Get one capture", true, McpApproval::None, "read one capture"),
    t("recall_status", "read", "Status", true, McpApproval::None, "read BetterRecall's status"),
    t("app_timeline", "read", "App timeline", true, McpApproval::None, "read which apps you used and when"),
    t("get_transcript", "read", "Audio transcript", true, McpApproval::None, "read audio transcripts"),
    t("list_apps", "read", "Apps used", true, McpApproval::None, "list the apps you used"),
    t("list_replays", "read", "Saved replays", true, McpApproval::None, "list your saved replays"),
    t("capture_neighbors", "read", "Captures before and after", true, McpApproval::None, "read the captures around one capture"),
    t("get_images", "images", "Screenshots from a period", false, McpApproval::AskImages, "get screenshots from your history"),
    t("get_app_screenshot", "images", "Latest screenshot of an app", false, McpApproval::AskImages, "get a screenshot of an app from your history"),
    t("capture_app_now", "images", "Capture an app now", false, McpApproval::AskImages, "take a screenshot of an app now"),
    t("get_replay_frames", "images", "Frames from a replay", false, McpApproval::AskImages, "get frames from a saved replay"),
    t("save_replay", "actions", "Save instant replay", false, McpApproval::Ask, "save the instant replay"),
    t("pause_capture", "actions", "Pause capture", false, McpApproval::AskEveryCall, "pause capture"),
    t("resume_capture", "actions", "Resume capture", false, McpApproval::None, "resume capture"),
    t("lock", "actions", "Lock history", true, McpApproval::None, "lock your history"),
    t("change_settings", "settings", "Change settings", false, McpApproval::AskEveryCall, "change BetterRecall settings"),
];

pub fn mcp_tool(name: &str) -> Option<&'static McpToolDef> {
    MCP_TOOLS.iter().find(|d| d.name == name)
}
