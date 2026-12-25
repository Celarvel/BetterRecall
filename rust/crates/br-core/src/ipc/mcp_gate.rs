// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! MCP tool approvals (plan 0.4.2 item 7.3): who the client is, standing approvals ("Always for
//! this client", stored; "Allow for 15 minutes", in memory) and the image rate limit.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use crate::win32::tick_count64;
use br_contracts::mcp_tools::{McpApproval, McpToolDef, mcp_tool};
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
        br_contracts::mcp_prompt::plain_name(base).chars().take(60).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpApprovalRequest {
    pub tool: &'static str,
    pub action: &'static str,
    pub approval: McpApproval,
    pub client: McpClientInfo,
    pub detail: Option<String>,
    pub via_cli: bool,
    pub keep: KeepCheck,
    pub pass_wait: Option<i32>,
}

// PRIVACY: "Always allow" needs this check of the user; without a method it is not offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeepCheck {
    #[default]
    No,
    Hello,
    Password,
}

pub struct McpApprovalReply {
    pub answer: McpApprovalAnswer,
    pub password: Option<Zeroizing<String>>,
}

impl From<McpApprovalAnswer> for McpApprovalReply {
    fn from(answer: McpApprovalAnswer) -> Self {
        Self { answer, password: None }
    }
}

impl McpApprovalRequest {
    pub fn answers(&self) -> Vec<McpApprovalAnswer> {
        let known = self.client.key.is_some();
        let keep = known && self.keep != KeepCheck::No;
        let mut out = match self.approval {
            McpApproval::None | McpApproval::Ask | McpApproval::AskImages | McpApproval::AskEveryCall => {
                vec![McpApprovalAnswer::Once]
            }
            McpApproval::AskRead => vec![McpApprovalAnswer::For15Minutes],
        };
        match self.approval {
            McpApproval::None => return out,
            McpApproval::Ask | McpApproval::AskRead if keep => out.push(McpApprovalAnswer::Always),
            McpApproval::AskImages if known => out.push(McpApprovalAnswer::For15Minutes),
            _ => {}
        }
        out.push(McpApprovalAnswer::Deny);
        out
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTemporaryApproval {
    pub id: String,
    pub client: String,
    pub display: String,
    pub tool: String,
    pub minutes_left: i64,
}

pub const TEMPORARY_MS: i64 = 15 * 60_000;

pub fn minutes_left(until: i64, now: i64) -> i64 {
    until.saturating_sub(now).max(0).saturating_add(59_999) / 60_000
}

struct ImageGrant {
    id: u64,
    display: String,
    until: i64,
}

const IMAGES_PER_MINUTE: usize = 60;
const STORED_VERSION: u32 = 2;

// PRIVACY: before version 2 the key of a script did not hold its content, so such an entry can match no program any more. An entry for a tool that takes no lasting approval has no effect either.
fn drop_without_effect(st: &mut StoredApprovals) -> bool {
    let count = |st: &StoredApprovals| (st.clients.len(), st.clients.values().map(|c| c.tools.len()).sum::<usize>());
    let before = count(st);
    if st.version < STORED_VERSION {
        st.clients.retain(|key, _| !key.starts_with("script:"));
    }
    for c in st.clients.values_mut() {
        c.tools.retain(|t| mcp_tool(t).is_some_and(|t| t.approval == McpApproval::Ask));
    }
    st.clients.retain(|_, c| !c.tools.is_empty());
    count(st) != before
}

pub struct McpGate {
    path: Option<PathBuf>,
    stored: Mutex<StoredApprovals>,
    image_grants: Mutex<HashMap<(String, &'static str), ImageGrant>>,
    next_id: AtomicU64,
    images_sent: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl McpGate {
    pub const FILE: &'static str = "mcp-approvals.json";

    pub fn new(home: Option<&Path>) -> Self {
        let path = home.map(|h| h.join(Self::FILE));
        let mut stored = path
            .as_deref()
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<StoredApprovals>(&b).ok())
            .unwrap_or_default();
        let cleaned = drop_without_effect(&mut stored);
        stored.version = STORED_VERSION;
        let gate = Self {
            path,
            stored: Mutex::new(stored),
            image_grants: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            images_sent: Mutex::new(HashMap::new()),
        };
        if cleaned {
            gate.save(&gate.stored.lock().unwrap_or_else(|e| e.into_inner()));
        }
        gate
    }

    fn save(&self, st: &StoredApprovals) {
        let Some(path) = &self.path else {
            return;
        };
        let Ok(bytes) = serde_json::to_vec_pretty(st) else {
            return;
        };
        let _ = crate::atomic_file::write_unsynced(path, &bytes);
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
                .is_some_and(|g| tick_count64() < g.until),
            McpApproval::AskRead | McpApproval::AskEveryCall => false,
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
                    // PRIVACY: a changed script gets a new key, and the approval of its old content ends here.
                    if key.starts_with("script:") {
                        st.clients.retain(|k, c| k == key || !k.starts_with("script:") || c.display != client.display);
                    }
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
                        .insert(
                            (key.clone(), tool.name),
                            ImageGrant {
                                id: self.next_id.fetch_add(1, Ordering::Relaxed),
                                display: client.display.clone(),
                                until: tick_count64() + TEMPORARY_MS,
                            },
                        );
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
                display: br_contracts::mcp_prompt::plain_name(&c.display),
                tools: c.tools.iter().cloned().collect(),
            })
            .collect()
    }

    pub fn temporary(&self) -> Vec<McpTemporaryApproval> {
        let now = tick_count64();
        let mut grants = self.image_grants.lock().unwrap_or_else(|e| e.into_inner());
        grants.retain(|_, g| now < g.until);
        let mut list: Vec<(u64, McpTemporaryApproval)> = grants
            .iter()
            .map(|((client, tool), g)| {
                let row = McpTemporaryApproval {
                    id: format!("m{}", g.id),
                    client: client.clone(),
                    display: br_contracts::mcp_prompt::plain_name(&g.display),
                    tool: (*tool).to_string(),
                    minutes_left: minutes_left(g.until, now),
                };
                (g.id, row)
            })
            .collect();
        list.sort_by_key(|(id, _)| *id);
        list.into_iter().map(|(_, row)| row).collect()
    }

    pub fn end_temporary(&self, id: &str) -> bool {
        let mut grants = self.image_grants.lock().unwrap_or_else(|e| e.into_inner());
        let before = grants.len();
        grants.retain(|_, g| format!("m{}", g.id) != id);
        grants.len() < before
    }

    // PRIVACY: turning a tool or MCP off ends its approvals, so turning it on again asks again.
    pub fn keep_temporary(&self, tool_on: impl Fn(&str) -> bool) {
        self.image_grants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(_, tool), _| tool_on(tool));
    }

    pub fn remove(&self, client: &str) -> bool {
        // LOCK: lock stored before image_grants; never acquire them in reverse order.
        let mut st = self.stored.lock().unwrap_or_else(|e| e.into_inner());
        let removed = st.clients.remove(client).is_some();
        if removed {
            self.save(&st);
        }
        let mut grants = self.image_grants.lock().unwrap_or_else(|e| e.into_inner());
        let before = grants.len();
        grants.retain(|(k, _), _| k != client);
        removed || grants.len() < before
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approvals_without_effect_leave_the_list_r5_5() {
        let _why = br_testwhy::why!("r5 5 (0.8.0): approvals of scripts from before the key held the content stayed in the list without effect, as did those of a script that changed since; both are removed");
        let base = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, PathBuf::from);
        let dir = base.join(format!("r5-approvals-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(McpGate::FILE);
        fs::write(&file, r#"{"version":1,"clients":{"script:old":{"display":"py","tools":["save_replay"]},"signer:A|a.exe":{"display":"A","tools":["save_replay","search_history"]},"exe:b":{"display":"B","tools":["get_images"]}}}"#).unwrap();
        let list = |g: &McpGate| g.standing().into_iter().map(|c| (c.client, c.tools.join(","))).collect::<Vec<_>>();
        let row = |key: &str| (key.to_string(), "save_replay".to_string());
        let gate = McpGate::new(Some(&dir));
        assert_eq!(vec![row("signer:A|a.exe")], list(&gate));
        assert!(!fs::read_to_string(&file).unwrap().contains("script:old"), "removed from the file too");
        let script = |key: &str, display: &str| McpClientInfo { key: Some(key.into()), display: display.into(), claim: None, check: McpClientCheck::ScriptHost };
        let save = mcp_tool("save_replay").unwrap();
        for (key, display) in [("script:one", "node running a.js"), ("script:other", "node running b.js"), ("script:two", "node running a.js")] {
            assert!(gate.record(&script(key, display), save, McpApprovalAnswer::Always));
        }
        let want = vec![row("script:other"), row("script:two"), row("signer:A|a.exe")];
        assert_eq!(want, list(&gate));
        assert_eq!(want, list(&McpGate::new(Some(&dir))), "new entries survive a restart");
        let _ = fs::remove_dir_all(&dir);
    }
}
