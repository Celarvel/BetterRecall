// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! The worker's view of `inference.laptopMode` (0.4.4): is this a power-limited laptop, is it on
//! battery now, and what may background models use.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use br_contracts::{LaptopMode, PowerPlan, PowerState, is_discrete_adapter};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

use crate::hosting::Log;
use crate::inference::dxgi::DxgiAdapters;

type BatterySource = Box<dyn Fn() -> bool + Send + Sync>;

/// Power state with the AC/battery read at most every [`PowerWatch::RECHECK`]; the plan is logged
/// once per change.
pub struct PowerWatch {
    mode: LaptopMode,
    power_limited: bool,
    on_battery: BatterySource,
    recheck: Duration,
    cached: Mutex<Option<(Instant, bool)>>,
    logged: Mutex<Option<PowerState>>,
}

impl PowerWatch {
    pub const RECHECK: Duration = Duration::from_secs(5);

    /// This PC: a battery (`GetSystemPowerStatus` `BatteryFlag`) and no DXGI adapter that is not
    /// integrated, software or Basic Render.
    pub fn probe(mode: LaptopMode) -> Self {
        let has_battery = has_battery();
        let discrete = DxgiAdapters::enumerate().iter().any(|a| {
            !a.is_basic_render()
                && is_discrete_adapter(a.vendor_id, a.dedicated_video_memory, a.is_software())
        });
        let w = Self::with_source(mode, has_battery && !discrete, Box::new(on_battery));
        Log::info(&format!(
            "power: battery {}, graphics card {}, laptop mode {} {}",
            if has_battery { "yes" } else { "no" },
            if discrete { "yes" } else { "no" },
            mode.as_str(),
            if w.power_limited { "applies" } else { "off" }
        ));
        w
    }

    /// A fixed power state (tests, and the test seam of the engine).
    pub fn fixed(mode: LaptopMode, state: PowerState) -> Self {
        let battery = state.on_battery;
        Self::with_source(mode, state.power_limited, Box::new(move || battery))
    }

    pub fn with_source(mode: LaptopMode, power_limited: bool, on_battery: BatterySource) -> Self {
        Self {
            mode,
            power_limited,
            on_battery,
            recheck: Self::RECHECK,
            cached: Mutex::new(None),
            logged: Mutex::new(None),
        }
    }

    /// Re-reads AC/battery after `every` instead of [`Self::RECHECK`] (tests: `Duration::ZERO`).
    pub fn recheck_every(mut self, every: Duration) -> Self {
        self.recheck = every;
        self
    }

    pub fn mode(&self) -> LaptopMode {
        self.mode
    }

    pub fn state(&self) -> PowerState {
        if !self.power_limited {
            return PowerState::default();
        }
        let mut c = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        let battery = match *c {
            Some((at, b)) if at.elapsed() < self.recheck => b,
            _ => {
                let b = (self.on_battery)();
                *c = Some((Instant::now(), b));
                b
            }
        };
        PowerState {
            power_limited: true,
            on_battery: battery,
        }
    }

    /// The plan now; logs the decision when the power state changed since the last call.
    pub fn plan(&self) -> PowerPlan {
        let state = self.state();
        let plan = PowerPlan::of(self.mode, state);
        let mut logged = self.logged.lock().unwrap_or_else(|e| e.into_inner());
        if *logged != Some(state) {
            *logged = Some(state);
            if state.power_limited {
                Log::info(&plan.describe(self.mode, state));
            }
        }
        plan
    }
}

fn power_status() -> Option<SYSTEM_POWER_STATUS> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.ok()?;
    Some(s)
}

/// `BatteryFlag` 128 is "no system battery", 255 "unknown".
fn has_battery() -> bool {
    power_status().is_some_and(|s| s.BatteryFlag != 128 && s.BatteryFlag != 255)
}

/// `ACLineStatus` 0 is offline (on battery); 1 online, 255 unknown.
fn on_battery() -> bool {
    power_status().is_some_and(|s| s.ACLineStatus == 0)
}
