// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Which device each AI model runs on: a device id that stays the same after a restart, the placement
//! the agent sends to the worker, and the worker's report of what really runs.

use std::collections::BTreeMap;
use std::fmt;

use crate::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR, KIND_WHISPER};
use serde::{Deserialize, Serialize};

use crate::model_check::SelfTest;
use crate::run_times::ModelRuns;

pub const PLACEMENT_OP: &str = "placement";
pub const AUTO_PLACEMENT_ENV: &str = "BR_AUTO_PLACEMENT";

pub fn auto_placement_on() -> bool {
    !cfg!(debug_assertions) || std::env::var_os(AUTO_PLACEMENT_ENV).is_none_or(|v| v != "0")
}

pub fn models_set_by_hand(text: &str, search: &str, filter: &str) -> Vec<&'static str> {
    let own = |device: &str| !matches!(device.trim(), "" | "auto");
    let (text, search, filter) = (own(text), own(search), own(filter));
    let models = [
        (KIND_OCR, text),
        (KIND_NER, text || search),
        (KIND_EMBEDDER, search),
        (KIND_WHISPER, search),
        (KIND_NSFW, filter),
    ];
    models.iter().filter(|m| m.1).map(|m| m.0).collect()
}

const CPU: &str = "cpu";
const NPU: &str = "npu";
const IGPU: &str = "igpu";
const GPU: &str = "gpu";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceClass {
    Cpu,
    Npu,
    Igpu,
    Gpu,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceId(String);

impl DeviceId {
    pub fn cpu() -> Self {
        Self(CPU.to_string())
    }

    pub fn npu() -> Self {
        Self(NPU.to_string())
    }

    pub fn card(integrated: bool, instance: &str) -> Self {
        let class = if integrated { IGPU } else { GPU };
        Self(format!("{class}:{}", instance.to_uppercase()))
    }

    pub fn from_setting(id: &str) -> Self {
        Self(id.trim().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_amd_card(&self) -> bool {
        self.0.contains(r"VEN_1002&")
    }

    pub fn class(&self) -> Option<DeviceClass> {
        match self.0.split(':').next().unwrap_or("") {
            CPU => Some(DeviceClass::Cpu),
            NPU => Some(DeviceClass::Npu),
            IGPU => Some(DeviceClass::Igpu),
            GPU => Some(DeviceClass::Gpu),
            _ => None,
        }
    }

    pub fn same_device(&self, other: &Self) -> bool {
        match (self.0.split_once(':'), other.0.split_once(':')) {
            (Some((_, a)), Some((_, b))) => a == b,
            _ => self == other,
        }
    }
}

// PRIVACY: the end of a Windows device instance id can be the serial number of the card, so logs show only the vendor and device part.
impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some((class, instance)) = self.0.split_once(':') else {
            return f.write_str(&self.0);
        };
        let model = instance.split('\\').find(|p| p.starts_with("VEN_")).unwrap_or("");
        let short: Vec<&str> = model.split('&').take(2).collect();
        if short.len() == 2 {
            write!(f, "{class}({})", short.join("&"))
        } else {
            f.write_str(class)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPlacement {
    pub device: DeviceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    pub generation: u64,
    pub models: BTreeMap<String, ModelPlacement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub amd: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Trouble {
    DoesNotLoad,
    DoesNotRun,
    DeviceReset,
    NotANumber,
    CardMemory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceTrouble {
    pub number: u64,
    pub model: String,
    pub device: DeviceId,
    pub what: Trouble,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelMove {
    pub model: String,
    pub generation: u64,
    pub from: DeviceId,
    pub to: DeviceId,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub ms: u64,
    pub memory_before_mb: u32,
    pub memory_after_mb: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningModel {
    pub device: DeviceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<String>,
    pub runtime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_device: Option<DeviceId>,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallback: bool,
}

impl RunningModel {
    pub fn as_placed(&self) -> ModelPlacement {
        ModelPlacement {
            device: self.device.clone(),
            precision: self.precision.clone(),
            runtime: Some(self.runtime.clone()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementReport {
    pub sequence: u64,
    pub generation: u64,
    pub models: BTreeMap<String, RunningModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs: Option<Vec<ModelRuns>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tests: Vec<SelfTest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moves: Vec<ModelMove>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub troubles: Vec<DeviceTrouble>,
}

impl PlacementReport {
    pub fn summary(&self) -> String {
        if self.models.is_empty() {
            return "nothing loaded".to_string();
        }
        self.models
            .iter()
            .map(|(name, m)| {
                format!(
                    "{name} {} {}{}",
                    m.device,
                    m.precision.as_deref().unwrap_or("-"),
                    if m.fallback { " (fallback)" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_cards_stay_apart_and_ids_are_not_logged_whole() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step B): two identical graphics cards must stay two devices, and the end of an instance id, which can be a serial number, must not reach a log");
        let a = DeviceId::card(false, r"PCI\VEN_1002&DEV_73FF&SUBSYS_1\6&aaaa&0&1");
        let b = DeviceId::card(false, r"PCI\VEN_1002&DEV_73FF&SUBSYS_1\6&bbbb&0&1");
        assert!(!a.same_device(&b));
        let relabelled = DeviceId::card(true, r"pci\ven_1002&dev_73ff&subsys_1\6&AAAA&0&1");
        assert!(a.same_device(&relabelled));
        assert!(!DeviceId::cpu().same_device(&DeviceId::npu()));
        assert_eq!(a.to_string(), "gpu(VEN_1002&DEV_73FF)");
    }
}
