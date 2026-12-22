// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.4 `inference.laptopMode` in the agent: on a laptop with a battery and no graphics card,
//! battery and AC changes defer image embedding, double the keyframe interval and, in
//! `igpuOnAcOnly`, restart the worker so its models move on or off the integrated GPU.

use std::sync::{Mutex, OnceLock};

use br_contracts::{LaptopMode, PowerPlan, PowerState, Settings};

use crate::host::hardware_probe::HardwareProbe;
use crate::util::AgentLog;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PowerTick {
    pub log: bool,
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

    pub fn state_of(&self, on_battery: bool) -> PowerState {
        let limited = self.power_limited();
        PowerState {
            power_limited: limited,
            on_battery: limited && on_battery,
        }
    }

    pub fn update(&self, mode: LaptopMode, state: PowerState, s: &Settings) -> PowerTick {
        let prev = self
            .last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace((mode, state));
        Self::transition(prev, (mode, state), Self::any_auto_device(s))
    }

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

    pub fn any_auto_device(s: &Settings) -> bool {
        (s.inference.device == "auto" && s.inference.runtime == "auto")
            || s.privacy.nsfw_device == "auto"
            || s.ocr.device == "auto"
    }

    pub fn tick(&self, s: &Settings, on_battery: bool) -> (PowerPlan, PowerTick) {
        let mode = LaptopMode::parse(&s.inference.laptop_mode);
        let state = self.state_of(on_battery);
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
        let _why = br_testwhy::why!("documented: laptop mode npuElseCpu logs state changes once and never restarts the worker on AC/battery switch (agents.md 3.3)");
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
        let _why = br_testwhy::why!("documented: laptop mode igpuOnAcOnly restarts the worker on AC/battery transitions only when an auto device is active (agents.md 3.3)");
        let m = LaptopMode::IgpuOnAcOnly;
        assert!(LaptopPower::transition(Some((m, AC)), (m, BATTERY), true).restart_worker);
        assert!(LaptopPower::transition(Some((m, BATTERY)), (m, AC), true).restart_worker);
        assert!(!LaptopPower::transition(Some((m, AC)), (m, BATTERY), false).restart_worker);
        let from = LaptopMode::NpuElseCpu;
        assert!(!LaptopPower::transition(Some((from, AC)), (m, BATTERY), true).restart_worker);
        let desk = PowerState::default();
        assert!(!LaptopPower::transition(Some((m, desk)), (m, desk), true).restart_worker);
    }

    #[test]
    fn the_tick_follows_the_debounced_power_state_it_is_given() {
        let _why = br_testwhy::why!("S21-B13: laptop mode igpuOnAcOnly read the charger directly, so a loose cable restarted the worker at every flip; it now follows the performance context, which waits 30 s");
        let mut s = Settings::default();
        s.inference.laptop_mode = "igpuOnAcOnly".into();
        let p = LaptopPower { limited: OnceLock::from(true), last: Mutex::default() };
        assert!(!p.tick(&s, false).1.restart_worker);
        assert_eq!(PowerTick::default(), p.tick(&s, false).1);
        assert!(p.tick(&s, true).1.restart_worker);
        assert!(p.tick(&s, false).1.restart_worker);
    }

    #[test]
    fn any_auto_device_looks_at_every_model_setting() {
        let _why = br_testwhy::why!("documented: explicit device settings override laptop mode; laptop device routing runs only if a model device is auto (agents.md 3.3)");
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
        let _why = br_testwhy::why!("documented: explicit inference.runtime overrides laptop device plan even when inference.device is auto (0d24076, agents.md 3.3)");
        let mut s = Settings::default();
        s.privacy.nsfw_device = "cpu".into();
        s.ocr.device = "cpu".into();
        s.inference.device = "auto".into();
        s.inference.runtime = "auto".into();
        assert!(LaptopPower::any_auto_device(&s));
        s.inference.runtime = "openvino".into();
        assert!(!LaptopPower::any_auto_device(&s));
    }
}
