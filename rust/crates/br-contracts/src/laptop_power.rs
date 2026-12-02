// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Power-limited laptop mode (0.4.4, `inference.laptopMode`): what background models may use on a
//! laptop with a battery and no graphics card, on AC and on battery. Pure; the agent and the worker
//! each probe the PC and apply the same plan.

/// `inference.laptopMode` values, in Settings order.
pub const LAPTOP_MODES: [&str; 3] = ["npuElseCpu", "igpuOnAcOnly", "npuElseWindowsOcr"];

/// `inference.laptopMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LaptopMode {
    /// Background models never on the integrated GPU: NPU when there is one, else the CPU.
    #[default]
    NpuElseCpu,
    /// The integrated GPU on AC (as on other PCs); on battery NPU, else the CPU.
    IgpuOnAcOnly,
    /// No PaddleOCR or image models on the CPU or integrated GPU: Windows OCR reads text, image
    /// embedding and the NSFW gate need an NPU (screens are then embedded by their text).
    NpuElseWindowsOcr,
}

impl LaptopMode {
    /// Unknown values read as the default.
    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "igpuOnAcOnly" => Self::IgpuOnAcOnly,
            "npuElseWindowsOcr" => Self::NpuElseWindowsOcr,
            _ => Self::NpuElseCpu,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NpuElseCpu => "npuElseCpu",
            Self::IgpuOnAcOnly => "igpuOnAcOnly",
            Self::NpuElseWindowsOcr => "npuElseWindowsOcr",
        }
    }
}

/// A graphics adapter that is not integrated, software or Microsoft Basic Render: more than 1 GB
/// of dedicated memory (the agent's integrated-adapter rule; Intel and AMD integrated GPUs report
/// at most a small carve-out). Pure.
pub fn is_discrete_adapter(vendor_id: u32, dedicated_bytes: u64, software: bool) -> bool {
    const VENDOR_MICROSOFT: u32 = 0x1414;
    !software && vendor_id != VENDOR_MICROSOFT && dedicated_bytes / 1_048_576 > 1024
}

/// The PC's power situation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PowerState {
    /// A laptop with a battery and no graphics card: the laptop mode applies.
    pub power_limited: bool,
    pub on_battery: bool,
}

impl PowerState {
    pub fn new(has_battery: bool, discrete_gpu: bool, on_battery: bool) -> Self {
        Self {
            power_limited: has_battery && !discrete_gpu,
            on_battery,
        }
    }

    /// `ac` or `battery`.
    pub const fn source(&self) -> &'static str {
        if self.on_battery { "battery" } else { "ac" }
    }
}

/// What background inference may do now. Off a power-limited laptop every field allows what it
/// did before 0.4.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerPlan {
    /// Background models (embedder, NSFW gate, PaddleOCR) may use a GPU. On these laptops every
    /// GPU is integrated (an AMD one can show up as a DirectML adapter).
    pub igpu_allowed: bool,
    /// Image embedding and the NSFW gate only on an NPU.
    pub image_models_npu_only: bool,
    /// PaddleOCR only on an NPU.
    pub paddle_npu_only: bool,
    /// Windows OCR reads instead of PaddleOCR (on battery; PaddleOCR again on AC).
    pub windows_ocr: bool,
    /// Image embedding waits for AC or an idle user.
    pub defer_image_embedding: bool,
    /// The keyframe interval is multiplied by this.
    pub keyframe_interval_factor: u32,
}

impl PowerPlan {
    pub const UNRESTRICTED: Self = Self {
        igpu_allowed: true,
        image_models_npu_only: false,
        paddle_npu_only: false,
        windows_ocr: false,
        defer_image_embedding: false,
        keyframe_interval_factor: 1,
    };

    pub fn of(mode: LaptopMode, p: PowerState) -> Self {
        if !p.power_limited {
            return Self::UNRESTRICTED;
        }
        let battery = p.on_battery;
        Self {
            igpu_allowed: mode == LaptopMode::IgpuOnAcOnly && !battery,
            image_models_npu_only: mode == LaptopMode::NpuElseWindowsOcr,
            paddle_npu_only: mode == LaptopMode::NpuElseWindowsOcr,
            windows_ocr: battery,
            defer_image_embedding: battery,
            keyframe_interval_factor: if battery { 2 } else { 1 },
        }
    }

    /// Effective `inference.device` for the embedder: an explicit choice wins; `auto` becomes
    /// `npu` (NPU, then the CPU) when the GPU is off limits and there is no NPU (with one, `auto`
    /// already leaves the GPU out). Pure.
    pub fn embedder_device<'a>(&self, setting: &'a str, has_npu: bool) -> &'a str {
        if setting == "auto" && !self.igpu_allowed && !has_npu {
            "npu"
        } else {
            setting
        }
    }

    /// The decision line logged once per power change.
    pub fn describe(&self, mode: LaptopMode, p: PowerState) -> String {
        if !p.power_limited {
            return format!(
                "power: {}, not a power-limited laptop: laptop mode off",
                p.source()
            );
        }
        let mut parts = vec![if self.igpu_allowed {
            "iGPU allowed"
        } else {
            "no iGPU"
        }];
        if self.image_models_npu_only {
            parts.push("image models and PaddleOCR NPU only");
        }
        parts.push(if self.windows_ocr {
            "Windows OCR"
        } else {
            "PaddleOCR"
        });
        if self.defer_image_embedding {
            parts.push("image embedding waits for AC or idle");
        }
        if self.keyframe_interval_factor > 1 {
            parts.push("keyframe interval doubled");
        }
        format!(
            "power: {}, laptop mode {}: {}",
            p.source(),
            mode.as_str(),
            parts.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AC: PowerState = PowerState {
        power_limited: true,
        on_battery: false,
    };
    const BATTERY: PowerState = PowerState {
        power_limited: true,
        on_battery: true,
    };

    #[test]
    fn modes_parse_and_print() {
        for m in LAPTOP_MODES {
            assert_eq!(m, LaptopMode::parse(m).as_str());
        }
        assert_eq!(LaptopMode::NpuElseCpu, LaptopMode::parse("nonsense"));
        assert_eq!(LaptopMode::NpuElseCpu, LaptopMode::default());
    }

    #[test]
    fn power_limited_needs_a_battery_and_no_graphics_card() {
        assert!(PowerState::new(true, false, false).power_limited);
        assert!(!PowerState::new(true, true, true).power_limited);
        assert!(!PowerState::new(false, false, false).power_limited);
        assert!(is_discrete_adapter(0x10DE, 4 << 30, false));
        assert!(!is_discrete_adapter(0x8086, 128 << 20, false));
        assert!(!is_discrete_adapter(0x1002, 512 << 20, false));
        assert!(!is_discrete_adapter(0x1414, 0, false));
        assert!(!is_discrete_adapter(0x10DE, 4 << 30, true));
    }

    #[test]
    fn other_pcs_are_unrestricted() {
        let desk = PowerState::new(false, true, false);
        for m in LAPTOP_MODES {
            assert_eq!(
                PowerPlan::UNRESTRICTED,
                PowerPlan::of(LaptopMode::parse(m), desk)
            );
        }
        let gaming_laptop_on_battery = PowerState::new(true, true, true);
        assert_eq!(
            PowerPlan::UNRESTRICTED,
            PowerPlan::of(LaptopMode::NpuElseCpu, gaming_laptop_on_battery)
        );
    }

    #[test]
    fn plans_per_mode_and_power_source() {
        let cpu_ac = PowerPlan::of(LaptopMode::NpuElseCpu, AC);
        assert!(!cpu_ac.igpu_allowed && !cpu_ac.windows_ocr && !cpu_ac.defer_image_embedding);
        assert_eq!(1, cpu_ac.keyframe_interval_factor);
        let cpu_bat = PowerPlan::of(LaptopMode::NpuElseCpu, BATTERY);
        assert!(!cpu_bat.igpu_allowed && cpu_bat.windows_ocr && cpu_bat.defer_image_embedding);
        assert_eq!(2, cpu_bat.keyframe_interval_factor);

        assert!(PowerPlan::of(LaptopMode::IgpuOnAcOnly, AC).igpu_allowed);
        assert!(!PowerPlan::of(LaptopMode::IgpuOnAcOnly, BATTERY).igpu_allowed);

        let w = PowerPlan::of(LaptopMode::NpuElseWindowsOcr, AC);
        assert!(!w.igpu_allowed && w.image_models_npu_only && w.paddle_npu_only);
        assert!(
            !w.windows_ocr,
            "on AC PaddleOCR runs when the NPU can take it"
        );
    }

    #[test]
    fn explicit_device_choices_win() {
        let p = PowerPlan::of(LaptopMode::NpuElseCpu, BATTERY);
        assert_eq!("npu", p.embedder_device("auto", false));
        assert_eq!("auto", p.embedder_device("auto", true));
        assert_eq!("gpu", p.embedder_device("gpu", false));
        assert_eq!("igpu", p.embedder_device("igpu", false));
        assert_eq!("cpu", p.embedder_device("cpu", false));
        let ac = PowerPlan::of(LaptopMode::IgpuOnAcOnly, AC);
        assert_eq!("auto", ac.embedder_device("auto", false));
    }

    #[test]
    fn decision_lines() {
        let m = LaptopMode::NpuElseCpu;
        assert_eq!(
            "power: battery, laptop mode npuElseCpu: no iGPU, Windows OCR, image embedding waits for AC or idle, keyframe interval doubled",
            PowerPlan::of(m, BATTERY).describe(m, BATTERY)
        );
        let m = LaptopMode::IgpuOnAcOnly;
        assert_eq!(
            "power: ac, laptop mode igpuOnAcOnly: iGPU allowed, PaddleOCR",
            PowerPlan::of(m, AC).describe(m, AC)
        );
        let desk = PowerState::new(false, true, false);
        assert_eq!(
            "power: ac, not a power-limited laptop: laptop mode off",
            PowerPlan::of(m, desk).describe(m, desk)
        );
    }
}
