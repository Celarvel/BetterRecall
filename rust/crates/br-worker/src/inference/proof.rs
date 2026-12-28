// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! What the runtimes themselves say about where a loaded graph runs. Collected only in the helper
//! process that checks a model on a device.

use std::sync::Mutex;

use super::{DeviceInfo, DeviceKind, PLUGIN_EP_PREFIX};

static LOADED: Mutex<Option<Vec<Loaded>>> = Mutex::new(None);

#[derive(Debug, Clone)]
pub struct Loaded {
    pub device: DeviceInfo,
    pub parts: Vec<(String, usize)>,
}

impl Loaded {
    fn expected(&self) -> &str {
        match self.device.ep.as_str() {
            "DirectML" => "DmlExecutionProvider",
            "QNN" => "QNNExecutionProvider",
            "OpenVINO" => &self.device.id,
            ep => ep.strip_prefix(PLUGIN_EP_PREFIX).unwrap_or("CPUExecutionProvider"),
        }
    }

    pub fn on_its_device(&self) -> bool {
        let all: usize = self.parts.iter().map(|p| p.1).sum();
        let here: usize = self.parts.iter().filter(|p| p.0 == self.expected()).map(|p| p.1).sum();
        here * 2 > all
    }

    pub fn line(&self) -> String {
        self.parts.iter().map(|(name, n)| format!("{name} {n}")).collect::<Vec<_>>().join(" + ")
    }
}

pub fn watch() {
    *LOADED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Vec::new());
}

pub fn watching() -> bool {
    LOADED.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

pub fn note(device: &DeviceInfo, parts: Vec<(String, usize)>) {
    if let Some(list) = LOADED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        list.push(Loaded { device: device.clone(), parts });
    }
}

pub fn on_devices() -> Vec<Loaded> {
    let list = LOADED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    list.unwrap_or_default().into_iter().filter(|l| l.device.kind != DeviceKind::Cpu).collect()
}
