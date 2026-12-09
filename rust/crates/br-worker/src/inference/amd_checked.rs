// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! AMD devices that passed the CPU reference check, per model kind (`cache\amd-checked.json`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AmdCheckedKind {
    pub model_hash: String,
    pub devices: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AmdChecked {
    #[serde(default)]
    pub kinds: BTreeMap<String, AmdCheckedKind>,
}

impl AmdChecked {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = PathBuf::from(format!("{}.tmp", path.display()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, path)
    }

    pub fn passed(&self, kind: &str, model_hash: &str, device_id: &str) -> bool {
        self.kinds
            .get(kind)
            .is_some_and(|k| k.model_hash == model_hash && k.devices.iter().any(|d| d == device_id))
    }

    pub fn set(&mut self, kind: &str, model_hash: &str, devices: Vec<String>) {
        self.kinds.insert(
            kind.to_string(),
            AmdCheckedKind {
                model_hash: model_hash.to_string(),
                devices,
            },
        );
    }

    pub fn record(path: &Path, kind: &str, model_hash: &str, devices: Vec<String>) -> std::io::Result<()> {
        let mut c = Self::load(path);
        c.set(kind, model_hash, devices);
        c.save(path)
    }
}
