// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Pauses, the user lock and screens still to be read that outlive the agent process (`holds.json` in the data folder).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use br_contracts::DataPaths;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::host::agent_state::{PauseController, ReadGate};
use crate::util::AgentLog;

const KEPT_REASONS: &[&str] = &["panic", "user", "ipc", "mcp"];
const READ_RETRIES: usize = 5;

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Holds {
    locked: bool,
    pauses: BTreeMap<String, Option<i64>>,
    #[serde(flatten)]
    extra: HoldExtra,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HoldExtra {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub paused_by: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub owed_purges: Vec<(i64, i64)>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub screens_unread: bool,
}

pub struct HoldFile {
    path: PathBuf,
    write: Mutex<()>,
}

impl HoldFile {
    pub fn new(home: &Path) -> Self {
        Self {
            path: DataPaths::holds_file(home),
            write: Mutex::new(()),
        }
    }

    // PRIVACY: A file that exists but cannot be read counts as paused and locked, so damage never starts capture or opens the history.
    pub fn restore(&self, gate: &ReadGate, pause: &PauseController, now: DateTime<Utc>) -> HoldExtra {
        let holds = match self.read() {
            Ok(None) => return HoldExtra::default(),
            Ok(Some(h)) => h,
            Err(e) => {
                AgentLog::warn_err("holds.json unreadable, starting paused and locked", &e.to_string());
                Holds {
                    locked: true,
                    pauses: BTreeMap::from([("user".to_string(), None)]),
                    extra: HoldExtra::default(),
                }
            }
        };
        if holds.locked {
            gate.lock_by_user();
        }
        let mut kept = Vec::new();
        for (reason, until) in &holds.pauses {
            let until = until.and_then(DateTime::from_timestamp_millis);
            if KEPT_REASONS.contains(&reason.as_str()) && until.is_none_or(|u| u > now) {
                pause.set(reason, until);
                kept.push(reason.as_str());
            }
        }
        AgentLog::info(&format!(
            "kept from the last run: locked={}, paused=[{}]",
            holds.locked,
            kept.join(", ")
        ));
        holds.extra
    }

    pub fn save(&self, gate: &ReadGate, pause: &PauseController, extra: impl FnOnce() -> HoldExtra) {
        // LOCK: write covers reading the state and replacing the file, so the last change is the one on disk.
        let _g = self.write.lock().unwrap_or_else(|e| e.into_inner());
        let holds = Holds {
            locked: gate.is_user_locked(),
            pauses: pause
                .holds(KEPT_REASONS)
                .into_iter()
                .map(|(r, until)| (r, until.map(|u| u.timestamp_millis())))
                .collect(),
            extra: extra(),
        };
        let res = if !holds.locked
            && holds.pauses.is_empty()
            && holds.extra.owed_purges.is_empty()
            && !holds.extra.screens_unread
        {
            match fs::remove_file(&self.path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        } else {
            serde_json::to_vec_pretty(&holds)
                .map_err(io::Error::other)
                .and_then(|b| br_core::atomic_file::write(&self.path, &b))
        };
        if let Err(e) = res {
            AgentLog::warn_err("holds.json not saved", &e.to_string());
        }
    }

    fn read(&self) -> io::Result<Option<Holds>> {
        let mut attempt = 0;
        let bytes = loop {
            match fs::read(&self.path) {
                Ok(b) => break b,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(_) if attempt < READ_RETRIES => {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(e),
            }
        };
        serde_json::from_slice(&bytes).map(Some).map_err(io::Error::other)
    }
}
