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
    fn is_here(&self, name: &str) -> bool {
        let first = |n: &str| if n == "GPU" { "GPU.0".to_string() } else { n.to_string() };
        match self.device.ep.as_str() {
            "DirectML" => name == "DmlExecutionProvider",
            "QNN" => name == "QNNExecutionProvider",
            "OpenVINO" => first(name) == first(&self.device.id),
            ep => name == ep.strip_prefix(PLUGIN_EP_PREFIX).unwrap_or("CPUExecutionProvider"),
        }
    }

    pub fn on_its_device(&self) -> bool {
        let all: usize = self.parts.iter().map(|p| p.1).sum();
        let here: usize = self.parts.iter().filter(|p| self.is_here(&p.0)).map(|p| p.1).sum();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_only_intel_card_has_two_names() {
        let _why = br_testwhy::why!("hand-check round 1 of 0.8.0: OpenVINO lists a single card as GPU and runs models on GPU.0, so every check on Intel graphics ended as 'ran elsewhere' and all models stayed on the processor; both names are the same card");
        let on = |id: &str, ran: &str| Loaded {
            device: DeviceInfo::new(DeviceKind::Gpu, id, "Intel UHD Graphics 630", "OpenVINO", Some(true)),
            parts: vec![(ran.to_string(), 1)],
        };
        assert!(on("GPU", "GPU.0").on_its_device());
        assert!(on("GPU.0", "GPU").on_its_device());
        assert!(on("GPU.1", "GPU.1").on_its_device());
        assert!(!on("GPU.1", "GPU.0").on_its_device());
        assert!(!on("GPU", "GPU.1").on_its_device());
        assert!(!on("GPU", "CPU").on_its_device());
    }
}
