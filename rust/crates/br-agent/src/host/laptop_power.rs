// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.4 `inference.laptopMode` in the agent: on a laptop with a battery and no graphics card,
//! battery and AC changes defer image embedding, double the keyframe interval and, in
//! `igpuOnAcOnly`, restart the worker so its models move on or off the integrated GPU. The
//! worker reads the power state itself for everything else (Windows OCR on battery).

use std::sync::{Mutex, OnceLock};

use br_contracts::{LaptopMode, PowerPlan, PowerState, Settings};

use crate::host::hardware_probe::HardwareProbe;
use crate::scheduling::SystemProbe;
use crate::util::AgentLog;

/// What one status tick does about the power state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PowerTick {
    /// Log the plan (first tick, and every change of mode or AC/battery).
    pub log: bool,
    /// Restart the worker so its models are placed again.
    pub restart_worker: bool,
}

#[derive(Default)]
pub struct LaptopPower {
    limited: OnceLock<bool>,
    last: Mutex<Option<(LaptopMode, PowerState)>>,
}

impl LaptopPower {
    pub fn new() -> Self {
        Self::default()
    }

    /// A battery and no graphics card; probed once.
    pub fn power_limited(&self) -> bool {
        *self.limited.get_or_init(|| {
            let battery = HardwareProbe::probe_battery();
            let discrete = HardwareProbe::discrete_gpu_present();
            AgentLog::info(&format!(
                "power: battery {}, graphics card {}: laptop mode {}",
                if battery { "yes" } else { "no" },
                if discrete { "yes" } else { "no" },
                if battery && !discrete {
                    "applies"
                } else {
                    "off"
                }
            ));
            battery && !discrete
        })
    }

    pub fn state_now(&self) -> PowerState {
        let limited = self.power_limited();
        PowerState {
            power_limited: limited,
            on_battery: limited && SystemProbe::on_battery(),
        }
    }

    /// Records the state of this tick and says what to do.
    pub fn update(&self, mode: LaptopMode, state: PowerState, s: &Settings) -> PowerTick {
        let prev = self
            .last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace((mode, state));
        Self::transition(prev, (mode, state), Self::any_auto_device(s))
    }

    /// Pure. A mode change restarts the worker through the settings diff, so only an AC/battery
    /// change in `igpuOnAcOnly` restarts it here, and only when a model may move (some device
    /// setting is `auto`; an explicit choice wins).
    pub fn transition(
        prev: Option<(LaptopMode, PowerState)>,
        now: (LaptopMode, PowerState),
        any_auto: bool,
    ) -> PowerTick {
        match prev {
            None => PowerTick {
                log: true,
                restart_worker: false,
            },
            Some(p) if p == now => PowerTick::default(),
            Some((mode, was)) => PowerTick {
                log: true,
                restart_worker: mode == now.0
                    && now.0 == LaptopMode::IgpuOnAcOnly
                    && now.1.power_limited
                    && was.on_battery != now.1.on_battery
                    && any_auto,
            },
        }
    }

    /// `inference.device` (with `inference.runtime` auto), `privacy.nsfwDevice` or `ocr.device`
    /// is `auto`.
    pub fn any_auto_device(s: &Settings) -> bool {
        (s.inference.device == "auto" && s.inference.runtime == "auto")
            || s.privacy.nsfw_device == "auto"
            || s.ocr.device == "auto"
    }

    /// The plan for `s` now, with what this tick has to do.
    pub fn tick(&self, s: &Settings) -> (PowerPlan, PowerTick) {
        let mode = LaptopMode::parse(&s.inference.laptop_mode);
        let state = self.state_now();
        let plan = PowerPlan::of(mode, state);
        let t = self.update(mode, state, s);
        if t.log {
            AgentLog::info(&plan.describe(mode, state));
        }
        (plan, t)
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
    fn first_tick_logs_and_changes_log_once() {
        let m = LaptopMode::NpuElseCpu;
        let first = LaptopPower::transition(None, (m, AC), true);
        assert_eq!((true, false), (first.log, first.restart_worker));
        assert_eq!(
            PowerTick::default(),
            LaptopPower::transition(Some((m, AC)), (m, AC), true)
        );
        let t = LaptopPower::transition(Some((m, AC)), (m, BATTERY), true);
        assert_eq!(
            (true, false),
            (t.log, t.restart_worker),
            "npuElseCpu never moves models"
        );
    }

    #[test]
    fn igpu_on_ac_only_restarts_the_worker_on_a_power_change() {
        let m = LaptopMode::IgpuOnAcOnly;
        assert!(LaptopPower::transition(Some((m, AC)), (m, BATTERY), true).restart_worker);
        assert!(LaptopPower::transition(Some((m, BATTERY)), (m, AC), true).restart_worker);
        // Explicit devices everywhere: nothing moves.
        assert!(!LaptopPower::transition(Some((m, AC)), (m, BATTERY), false).restart_worker);
        // A mode change restarts through the settings diff, not here.
        let from = LaptopMode::NpuElseCpu;
        assert!(!LaptopPower::transition(Some((from, AC)), (m, BATTERY), true).restart_worker);
        // Not a power-limited laptop.
        let desk = PowerState::default();
        assert!(!LaptopPower::transition(Some((m, desk)), (m, desk), true).restart_worker);
    }

    #[test]
    fn any_auto_device_looks_at_every_model_setting() {
        let mut s = Settings::default();
        assert!(LaptopPower::any_auto_device(&s));
        s.inference.device = "cpu".into();
        s.privacy.nsfw_device = "npu".into();
        s.ocr.device = "cpu".into();
        assert!(!LaptopPower::any_auto_device(&s));
        s.ocr.device = "auto".into();
        assert!(LaptopPower::any_auto_device(&s));
    }

    #[test]
    fn explicit_runtime_disables_laptop_device_plan() {
        let mut s = Settings::default();
        s.privacy.nsfw_device = "cpu".into();
        s.ocr.device = "cpu".into();
        s.inference.device = "auto".into();
        s.inference.runtime = "auto".into();
        assert!(LaptopPower::any_auto_device(&s));
        s.inference.runtime = "openvino".into();
        assert!(!LaptopPower::any_auto_device(&s));
    }

    #[test]
    fn keyframe_interval_doubles_with_the_factor() {
        use crate::capture::CaptureService;
        assert_eq!(2000, CaptureService::keyframe_interval_ms(2000, 1));
        assert_eq!(4000, CaptureService::keyframe_interval_ms(2000, 2));
        assert_eq!(500, CaptureService::keyframe_interval_ms(100, 0));
        assert_eq!(120_000, CaptureService::keyframe_interval_ms(90_000, 2));
        let plan = PowerPlan::of(LaptopMode::NpuElseCpu, BATTERY);
        assert_eq!(
            4000,
            CaptureService::keyframe_interval_ms(2000, plan.keyframe_interval_factor)
        );
    }
}
