// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Model files the worker reports to the agent through `cache\` (0.4.3).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::atomic_file;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelFileList {
    pub components: BTreeMap<String, BTreeSet<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub later: Option<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub later_added: BTreeSet<String>,
}

impl ModelFileList {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.components.is_empty() && self.later.is_none() && self.later_added.is_empty()
    }

    // LOCK: The agent and the worker both change these lists; reload, change and save under one lock file, or one of them loses the other's entry.
    pub fn update(path: &Path, change: impl Fn(&mut Self) -> bool) -> io::Result<()> {
        if !change(&mut Self::load(path)) {
            return Ok(());
        }
        let _turn = atomic_file::lock(path)?;
        let mut list = Self::load(path);
        if !change(&mut list) {
            return Ok(());
        }
        if list.is_empty() {
            return fs::remove_file(path);
        }
        list.save(path)
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        atomic_file::write_unsynced(path, &json)
    }

    pub fn drop_later(&mut self, drops: impl Fn(&str) -> bool) -> bool {
        let gone: Vec<String> = self.later_added.iter().filter(|id| drops(id)).cloned().collect();
        for id in &gone {
            self.later_added.remove(id);
            self.components.remove(id);
        }
        !gone.is_empty()
    }

    pub fn add(&mut self, component: &str, files: &[&str]) -> bool {
        let is_new = !self.components.contains_key(component);
        let set = self.components.entry(component.to_string()).or_default();
        if files.is_empty() {
            let changed = is_new || !set.is_empty();
            set.clear();
            return changed;
        }
        if !is_new && set.is_empty() {
            return false;
        }
        let mut changed = is_new;
        for f in files {
            changed |= set.insert((*f).to_string());
        }
        changed
    }

    pub fn set(&mut self, component: &str, files: &[&str]) -> bool {
        let new: BTreeSet<String> = files.iter().map(|f| (*f).to_string()).collect();
        self.components.insert(component.to_string(), new.clone()) != Some(new)
    }

    pub fn record(path: &Path, component: &str, files: &[&str]) -> io::Result<()> {
        Self::update(path, |list| list.add(component, files))
    }

    pub fn record_set(path: &Path, component: &str, files: &[&str]) -> io::Result<()> {
        Self::update(path, |list| list.set(component, files))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_set_and_whole_component() {
        let _why = br_testwhy::why!("documented: ModelFileList empty file list denotes whole component and replaces single-file entries in models-needed/used.json (agents.md 2.1)");
        let mut l = ModelFileList::default();
        assert!(l.add("ocr", &["rec-br-lite.onnx"]));
        assert!(!l.add("ocr", &["rec-br-lite.onnx"]));
        assert!(l.add("ocr", &[]), "whole component replaces single files");
        assert!(l.components["ocr"].is_empty());
        assert!(l.set("nsfw-classifier", &["model_int8.onnx"]));
        assert!(!l.set("nsfw-classifier", &["model_int8.onnx"]));
        assert!(l.set("nsfw-classifier", &["model_fp32.onnx"]));
    }

    #[test]
    fn record_round_trips_through_a_file() {
        let _why = br_testwhy::why!("documented: models-needed.json and models-used.json persist components map atomically in JSON format (agents.md 2.1)");
        let dir = std::env::temp_dir().join(format!("br-mfl-{}", std::process::id()));
        let path = dir.join("cache").join("models-needed.json");
        let _ = fs::remove_dir_all(&dir);
        assert!(ModelFileList::load(&path).is_empty());
        ModelFileList::record(&path, "siglip2-base", &[]).unwrap();
        ModelFileList::record(&path, "ocr", &["rec-th.onnx", "dict-th.txt"]).unwrap();
        let l = ModelFileList::load(&path);
        assert!(l.components["siglip2-base"].is_empty());
        assert_eq!(l.components["ocr"].len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_records_keep_every_entry_f13() {
        let _why = br_testwhy::why!("F13: agent and worker changed models-needed/used.json without a lock and lost each other's entries; ModelFileList::update reloads and saves under a lock file");
        let dir = std::env::temp_dir().join(format!("br-mfl-lock-{}", std::process::id()));
        let path = dir.join("models-used.json");
        let _ = fs::remove_dir_all(&dir);
        std::thread::scope(|s| {
            for t in 0..4 {
                let path = &path;
                s.spawn(move || {
                    for i in 0..10 {
                        ModelFileList::record(path, &format!("c{t}-{i}"), &["a.onnx"]).unwrap();
                    }
                });
            }
        });
        assert_eq!(40, ModelFileList::load(&path).components.len());
        ModelFileList::update(&path, |l| !std::mem::take(l).is_empty()).unwrap();
        assert!(!path.exists(), "an emptied list leaves no file");
        let _ = fs::remove_dir_all(&dir);
    }
}
