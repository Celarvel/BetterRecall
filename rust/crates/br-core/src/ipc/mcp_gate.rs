// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! MCP tool approvals (plan 0.4.2 item 7.3): who the client is, standing approvals ("Always for
//! this client", stored; "Allow for 15 minutes", in memory) and the image rate limit.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use br_contracts::mcp_tools::{McpApproval, McpToolDef};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct McpClientInfo {
    pub key: Option<String>,
    pub display: String,
    pub claim: Option<String>,
    pub check: McpClientCheck,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpClientCheck {
    #[default]
    Unknown,
    Signed,
    Unsigned,
    ScriptHost,
    RelayCopy,
}

impl McpClientInfo {
    pub fn unknown() -> Self {
        Self {
            key: None,
            display: br_contracts::mcp_prompt::UNKNOWN_PROGRAM.to_string(),
            claim: None,
            check: McpClientCheck::Unknown,
        }
    }

    pub fn label(&self) -> String {
        let base = self.display.split(" (").next().unwrap_or(&self.display);
        base.chars().filter(|c| !c.is_control()).take(60).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpApprovalRequest {
    pub tool: &'static str,
    pub action: &'static str,
    pub approval: McpApproval,
    pub client: McpClientInfo,
    pub detail: Option<String>,
}

impl McpApprovalRequest {
    pub fn answers(&self) -> Vec<McpApprovalAnswer> {
        match self.approval {
            McpApproval::None => vec![McpApprovalAnswer::Once],
            McpApproval::Ask if self.client.key.is_some() => vec![
                McpApprovalAnswer::Once,
                McpApprovalAnswer::Always,
                McpApprovalAnswer::Deny,
            ],
            McpApproval::AskImages if self.client.key.is_some() => vec![
                McpApprovalAnswer::Once,
                McpApprovalAnswer::For15Minutes,
                McpApprovalAnswer::Deny,
            ],
            McpApproval::Ask | McpApproval::AskImages | McpApproval::AskEveryCall => {
                vec![McpApprovalAnswer::Once, McpApprovalAnswer::Deny]
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpApprovalAnswer {
    Deny,
    Once,
    Always,
    For15Minutes,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct StoredClient {
    display: String,
    tools: BTreeSet<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct StoredApprovals {
    version: u32,
    clients: BTreeMap<String, StoredClient>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpStandingApproval {
    pub client: String,
    pub display: String,
    pub tools: Vec<String>,
}

const IMAGE_GRANT: Duration = Duration::from_secs(15 * 60);
const IMAGES_PER_MINUTE: usize = 60;

pub struct McpGate {
    path: Option<PathBuf>,
    stored: Mutex<StoredApprovals>,
    image_grants: Mutex<HashMap<(String, &'static str), Instant>>,
    images_sent: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl McpGate {
    pub const FILE: &'static str = "mcp-approvals.json";

    pub fn new(home: Option<&Path>) -> Self {
        let path = home.map(|h| h.join(Self::FILE));
        let stored = path
            .as_deref()
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<StoredApprovals>(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            stored: Mutex::new(stored),
            image_grants: Mutex::new(HashMap::new()),
            images_sent: Mutex::new(HashMap::new()),
        }
    }

    fn save(&self, st: &StoredApprovals) {
        let Some(path) = &self.path else {
            return;
        };
        let Ok(bytes) = serde_json::to_vec_pretty(st) else {
            return;
        };
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, &bytes).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }

    // PRIVACY: unidentified clients and AskEveryCall tools never get standing approval; every call must be confirmed.
    pub fn granted(&self, client: &McpClientInfo, tool: &McpToolDef) -> bool {
        let Some(key) = &client.key else {
            return false;
        };
        match tool.approval {
            McpApproval::None => true,
            McpApproval::Ask => self
                .stored
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clients
                .get(key)
                .is_some_and(|c| c.tools.contains(tool.name)),
            McpApproval::AskImages => self
                .image_grants
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(key.clone(), tool.name))
                .is_some_and(|until| Instant::now() < *until),
            McpApproval::AskEveryCall => false,
        }
    }

    pub fn record(
        &self,
        client: &McpClientInfo,
        tool: &McpToolDef,
        answer: McpApprovalAnswer,
    ) -> bool {
        match answer {
            McpApprovalAnswer::Deny => false,
            McpApprovalAnswer::Once => true,
            McpApprovalAnswer::Always => {
                if tool.approval == McpApproval::Ask
                    && let Some(key) = &client.key
                {
                    let mut st = self.stored.lock().unwrap_or_else(|e| e.into_inner());
                    st.version = 1;
                    let entry = st.clients.entry(key.clone()).or_default();
                    entry.display = client.display.clone();
                    entry.tools.insert(tool.name.to_string());
                    self.save(&st);
                }
                true
            }
            McpApprovalAnswer::For15Minutes => {
                if tool.approval == McpApproval::AskImages
                    && let Some(key) = &client.key
                {
                    self.image_grants
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert((key.clone(), tool.name), Instant::now() + IMAGE_GRANT);
                }
                true
            }
        }
    }

    pub fn standing(&self) -> Vec<McpStandingApproval> {
        let st = self.stored.lock().unwrap_or_else(|e| e.into_inner());
        st.clients
            .iter()
            .map(|(k, c)| McpStandingApproval {
                client: k.clone(),
                display: c.display.clone(),
                tools: c.tools.iter().cloned().collect(),
            })
            .collect()
    }

    pub fn remove(&self, client: &str) -> bool {
        // LOCK: lock stored before image_grants; never acquire them in reverse order.
        let mut st = self.stored.lock().unwrap_or_else(|e| e.into_inner());
        let removed = st.clients.remove(client).is_some();
        if removed {
            self.save(&st);
        }
        self.image_grants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(k, _), _| k != client);
        removed
    }

    pub fn clear_temporary(&self) {
        self.image_grants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    // PRIVACY: cap outbound MCP images per client in a 60-second sliding window under one lock.
    pub fn take_images(&self, client: &McpClientInfo, n: usize) -> bool {
        let key = client.key.clone().unwrap_or_else(|| client.display.clone());
        let now = Instant::now();
        let mut map = self.images_sent.lock().unwrap_or_else(|e| e.into_inner());
        let q = map.entry(key).or_default();
        while q
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
        {
            q.pop_front();
        }
        if q.len() + n > IMAGES_PER_MINUTE {
            return false;
        }
        q.extend(std::iter::repeat_n(now, n));
        true
    }
}
