// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Model files the worker reports to the agent through `cache\` (0.4.3).
//!
//! - `models-needed.json`: files the worker wanted but the models folder leaves out (a backend
//!   the hardware probe did not expect, a pruned precision, an OCR script, SigLIP 2 after an NPU
//!   failure). The agent shows a banner; the files come only when the user clicks Download.
//! - `models-used.json`: files the worker loaded per component. After a benchmark the agent prunes
//!   the NSFW precision and the OCR scripts nobody loaded.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Per component, the files concerned. An empty set means the whole component.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelFileList {
    pub components: BTreeMap<String, BTreeSet<String>>,
}

impl ModelFileList {
    /// The list at `path`; empty when there is none or it cannot be read.
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.components.is_empty()
    }

    /// Writes through a temporary file so the other process never reads half of it.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut tmp = path.as_os_str().to_os_string();
        tmp.push(".tmp");
        let text = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        fs::write(&tmp, text)?;
        fs::rename(&tmp, path)
    }

    /// Adds `files` of `component` (none: the whole component). True when the list changed.
    pub fn add(&mut self, component: &str, files: &[&str]) -> bool {
        let is_new = !self.components.contains_key(component);
        let set = self.components.entry(component.to_string()).or_default();
        if files.is_empty() {
            let changed = is_new || !set.is_empty();
            set.clear();
            return changed;
        }
        if !is_new && set.is_empty() {
            // Already the whole component.
            return false;
        }
        let mut changed = is_new;
        for f in files {
            changed |= set.insert((*f).to_string());
        }
        changed
    }

    /// Replaces the files of `component` with `files`. True when the list changed.
    pub fn set(&mut self, component: &str, files: &[&str]) -> bool {
        let new: BTreeSet<String> = files.iter().map(|f| (*f).to_string()).collect();
        self.components.insert(component.to_string(), new.clone()) != Some(new)
    }

    /// Reads `path`, adds `files` of `component` and writes it back when that changed it.
    pub fn record(path: &Path, component: &str, files: &[&str]) -> io::Result<()> {
        let mut list = Self::load(path);
        if list.add(component, files) {
            list.save(path)?;
        }
        Ok(())
    }

    /// Reads `path`, replaces the files of `component` and writes it back when that changed it.
    pub fn record_set(path: &Path, component: &str, files: &[&str]) -> io::Result<()> {
        let mut list = Self::load(path);
        if list.set(component, files) {
            list.save(path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_set_and_whole_component() {
        let mut l = ModelFileList::default();
        assert!(l.add("ocr", &["rec-korean.onnx"]));
        assert!(!l.add("ocr", &["rec-korean.onnx"]));
        assert!(l.add("ocr", &[]), "whole component replaces single files");
        assert!(l.components["ocr"].is_empty());
        assert!(l.set("nsfw-classifier", &["model_int8.onnx"]));
        assert!(!l.set("nsfw-classifier", &["model_int8.onnx"]));
        assert!(l.set("nsfw-classifier", &["model_fp32.onnx"]));
    }

    #[test]
    fn record_round_trips_through_a_file() {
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
}
