// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! What the worker tells the agent about model files through `cache\` (0.4.3): files it wanted
//! but the models folder leaves out (`models-needed.json`, shown as a banner with a Download
//! button) and files it loaded (`models-used.json`, for the post-benchmark pruning).

use std::path::PathBuf;
use std::sync::Mutex;

use br_contracts::{DataPaths, ModelFileList};

use crate::hosting::Log;
use crate::models::manifest::ModelManifest;

static HOME: Mutex<Option<PathBuf>> = Mutex::new(None);

thread_local! {
    static THREAD_HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

pub fn init(home: PathBuf) {
    THREAD_HOME.with(|h| *h.borrow_mut() = Some(home.clone()));
    *HOME.lock().unwrap_or_else(|e| e.into_inner()) = Some(home);
}

pub fn init_thread(home: PathBuf) {
    THREAD_HOME.with(|h| *h.borrow_mut() = Some(home));
}

fn home() -> Option<PathBuf> {
    THREAD_HOME
        .with(|h| h.borrow().clone())
        .or_else(|| HOME.lock().unwrap_or_else(|e| e.into_inner()).clone())
}

fn component(m: &ModelManifest) -> String {
    m.dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| m.name.clone())
}

pub fn need(m: &ModelManifest, files: &[&str]) {
    let mut list: Vec<String> = Vec::new();
    for f in files {
        list.push((*f).to_string());
        if let Some(stem) = f.strip_suffix(".xml") {
            let bin = format!("{stem}.bin");
            if m.files.iter().any(|x| x.file == bin) {
                list.push(bin);
            }
        }
    }
    let refs: Vec<&str> = list.iter().map(String::as_str).collect();
    record_need(&component(m), &refs);
}

pub fn need_component(component: &str) {
    record_need(component, &[]);
}

fn record_need(component: &str, files: &[&str]) {
    let Some(home) = home() else { return };
    Log::warn(&format!(
        "model files wanted but not installed: {component} [{}]",
        files.join(", ")
    ));
    if let Err(e) = ModelFileList::record(&DataPaths::models_needed(&home), component, files) {
        Log::warn(&format!("models-needed.json: {e}"));
    }
}

pub fn not_needed(m: &ModelManifest) {
    let Some(home) = home() else { return };
    let path = DataPaths::models_needed(&home);
    let component = component(m);
    if !ModelFileList::load(&path).components.contains_key(&component) {
        return;
    }
    if let Err(e) = ModelFileList::update(&path, |l| l.components.remove(&component).is_some()) {
        Log::warn(&format!("models-needed.json: {e}"));
    }
}

pub fn used_files(m: &ModelManifest) -> Option<Vec<String>> {
    let home = home()?;
    ModelFileList::load(&DataPaths::models_used(&home))
        .components
        .get(&component(m))
        .map(|s| s.iter().cloned().collect())
}

pub fn used(m: &ModelManifest, files: &[&str]) {
    let Some(home) = home() else { return };
    if let Err(e) = ModelFileList::record_set(&DataPaths::models_used(&home), &component(m), files)
    {
        Log::warn(&format!("models-used.json: {e}"));
    }
}
