// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.6 M3: Whisper model choice (`large-v3-turbo`, `small`, `base`) by device and setting.

use std::path::Path;

use crate::inference::DeviceKind;
use crate::models::catalog::ModelCatalog;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WhisperModel {
    LargeV3Turbo,
    Small,
    Base,
}

impl WhisperModel {
    pub const fn component_id(self) -> &'static str {
        match self {
            Self::LargeV3Turbo => ModelCatalog::WHISPER,
            Self::Small => ModelCatalog::WHISPER_SMALL,
            Self::Base => ModelCatalog::WHISPER_BASE,
        }
    }

    pub const fn setting_name(self) -> &'static str {
        match self {
            Self::LargeV3Turbo => br_contracts::whisper_models::LARGE,
            Self::Small => br_contracts::whisper_models::SMALL,
            Self::Base => br_contracts::whisper_models::BASE,
        }
    }

    pub fn from_setting(setting: &str) -> Option<Self> {
        match setting.trim().to_ascii_lowercase().as_str() {
            "large-v3-turbo" => Some(Self::LargeV3Turbo),
            "small" => Some(Self::Small),
            "base" => Some(Self::Base),
            _ => None,
        }
    }

    pub fn installed(model_dir: &Path) -> Vec<Self> {
        let mut out = Vec::new();
        for m in [Self::LargeV3Turbo, Self::Small, Self::Base] {
            if ModelCatalog::whisper_present_named(model_dir, m.component_id()) {
                out.push(m);
            }
        }
        out
    }

    pub fn pick(setting: &str, device: DeviceKind, installed: &[Self]) -> Option<Self> {
        if installed.is_empty() {
            return None;
        }
        let wanted = Self::from_setting(setting).unwrap_or(match device {
            DeviceKind::Npu | DeviceKind::Gpu => Self::LargeV3Turbo,
            DeviceKind::Cpu => Self::Small,
        });
        let order: [Self; 3] = match wanted {
            Self::LargeV3Turbo => [Self::LargeV3Turbo, Self::Small, Self::Base],
            Self::Small => match device {
                DeviceKind::Npu | DeviceKind::Gpu => [Self::Small, Self::LargeV3Turbo, Self::Base],
                DeviceKind::Cpu => [Self::Small, Self::Base, Self::LargeV3Turbo],
            },
            Self::Base => [Self::Base, Self::Small, Self::LargeV3Turbo],
        };
        order
            .into_iter()
            .find(|candidate| installed.contains(candidate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [WhisperModel; 3] = [
        WhisperModel::LargeV3Turbo,
        WhisperModel::Small,
        WhisperModel::Base,
    ];

    #[test]
    fn pick_matches_device_and_fallback_order() {
        let _why = br_testwhy::why!("documented: audio.whisperModel auto picks large-v3-turbo on accel, small on CPU, with installed fallback order (agents.md 3.3)");
        assert_eq!(
            Some(WhisperModel::LargeV3Turbo),
            WhisperModel::pick("auto", DeviceKind::Npu, &ALL)
        );
        assert_eq!(
            Some(WhisperModel::LargeV3Turbo),
            WhisperModel::pick("auto", DeviceKind::Gpu, &ALL)
        );
        assert_eq!(
            Some(WhisperModel::Small),
            WhisperModel::pick("auto", DeviceKind::Cpu, &ALL)
        );
        assert_eq!(
            Some(WhisperModel::LargeV3Turbo),
            WhisperModel::pick("auto", DeviceKind::Cpu, &[WhisperModel::LargeV3Turbo])
        );
        assert_eq!(
            Some(WhisperModel::Small),
            WhisperModel::pick("base", DeviceKind::Cpu, &[WhisperModel::Small])
        );
        assert_eq!(None, WhisperModel::pick("auto", DeviceKind::Cpu, &[]));
    }
}
