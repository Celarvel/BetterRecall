// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! MCP tool approvals (plan 0.4.2 item 7.3): who the client is, standing approvals ("Always for
//! this client", stored; "Allow for 15 minutes", in memory) and the image rate limit.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use br_contracts::mcp_tools::{McpApproval, McpToolDef};
use serde::{Deserialize, Serialize};

/// The verified program behind one MCP connection (agent walks server -> relay -> client).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct McpClientInfo {
    /// Stable identity: `signer:<subject>|<image>` or `sha256:<hex>|<image>`; `None` when the chain
    /// could not be verified (then every call asks and "Always" is not offered).
    pub key: Option<String>,
    /// What the prompt shows first, e.g. `Claude (C:\...\Claude.exe, signed by Anthropic, PBC)`.
    pub display: String,
    /// The name the client gave in its handshake: only a claim.
    pub claim: Option<String>,
    /// What the agent could check about the program; the prompt text follows it (sweep 12 V3).
    pub check: McpClientCheck,
}

/// The result of the agent's check of an MCP client program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpClientCheck {
    /// The process chain or the signature could not be checked.
    #[default]
    Unknown,
    /// A valid signature; `display` names the signer.
    Signed,
    /// No signature; identified by its file hash only (`key` is `None` when it was too big to hash).
    Unsigned,
    /// A shell or script host: every script it runs shares its identity.
    ScriptHost,
    /// A copy of the BetterRecall MCP relay outside the install folder: any program can start it.
    RelayCopy,
}

impl McpClientInfo {
    pub fn unknown() -> Self {
        Self {
            key: None,
            display: "An unknown program".to_string(),
            claim: None,
            check: McpClientCheck::Unknown,
        }
    }

    /// Short name for audit lines and "Paused by <client>".
    pub fn label(&self) -> String {
        let base = self.display.split(" (").next().unwrap_or(&self.display);
        base.chars().filter(|c| !c.is_control()).take(60).collect()
    }
}

/// One prompt the agent shows: "<client> wants to <action>".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpApprovalRequest {
    pub tool: &'static str,
    pub action: &'static str,
    pub approval: McpApproval,
    pub client: McpClientInfo,
    /// What exactly the call does, shown in the prompt (`change_settings`: each key, old -> new).
    pub detail: Option<String>,
}

impl McpApprovalRequest {
    /// Answers the prompt may offer, in button order.
    pub fn answers(&self) -> Vec<McpApprovalAnswer> {
        match self.approval {
            McpApproval::None => vec![McpApprovalAnswer::Once],
            McpApproval::Ask if self.client.key.is_some() => vec![
                McpApprovalAnswer::Once,
                McpApprovalAnswer::Always,
                McpApprovalAnswer::Deny,
            ],
            // Sweep 10 L2: a 15-minute grant needs an identity to bind to.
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

/// A stored "Always for this client" approval, for the MCP page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpStandingApproval {
    pub client: String,
    pub display: String,
    pub tools: Vec<String>,
}

const IMAGE_GRANT: Duration = Duration::from_secs(15 * 60);
const IMAGES_PER_MINUTE: usize = 60;

/// Standing approvals and the image rate limit. "Always" grants live in `<data>\mcp-approvals.json`.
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

    /// A standing approval covers this call (never for `AskEveryCall`).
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

    /// Records the answer's standing part. Returns whether the call may run.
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

    /// Removes one client's stored approvals; `true` when there were any.
    pub fn remove(&self, client: &str) -> bool {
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

    /// Drops the in-memory 15-minute image grants (lock, panic).
    pub fn clear_temporary(&self) {
        self.image_grants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Takes `n` images from the client's 60-per-minute budget; `false` (nothing taken) when over.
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
