// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Pure scheduling governance decisions and system load probe (`Governance.cs`).

use std::collections::HashMap;
use std::ffi::c_void;
use std::time::Duration;

use br_contracts::{CaptureSettings, GovernanceSettings, PerfBudget, Settings};
use windows::Win32::Foundation::{FILETIME, HANDLE};
use br_contracts::gpu_yield::{is_compute_engine, pdh_instance_engtype, pdh_instance_pid};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetSystemTimes, IDLE_PRIORITY_CLASS,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetPriorityClass,
    SetProcessInformation, SetThreadInformation, ThreadPowerThrottling,
};
use windows::Win32::UI::Shell::SHQueryUserNotificationState;

use crate::native::filetime_to_u64;
use crate::scheduling::gpu_apps::{GpuRead, gpu_counters};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum UserNotificationState {
    Unknown = 0,
    NotPresent = 1,
    Busy = 2,
    FullscreenD3D = 3,
    Presentation = 4,
    AcceptsNotifications = 5,
    QuietTime = 6,
    App = 7,
}

impl UserNotificationState {
    pub fn from_raw(v: i32) -> Self {
        match v {
            1 => Self::NotPresent,
            2 => Self::Busy,
            3 => Self::FullscreenD3D,
            4 => Self::Presentation,
            5 => Self::AcceptsNotifications,
            6 => Self::QuietTime,
            7 => Self::App,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GovernanceInputs {
    pub cpu_percent: f64,
    pub gpu_percent: Option<f64>,
    pub gpu_pending: bool,
    pub on_battery: bool,
    pub notification: UserNotificationState,
    pub user_idle_ms: i64,
}

impl GovernanceInputs {
    fn set_gpu(&mut self, read: GpuRead, own_gpu_pids: impl FnOnce() -> Vec<u32>) {
        match read {
            GpuRead::Ready(c) => self.gpu_percent = Some(busiest_engine_percent(&c.engines, &own_gpu_pids())),
            GpuRead::Pending => self.gpu_pending = true,
            GpuRead::Unavailable => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GovernanceDecision {
    pub run: bool,
    pub reason: &'static str,
    pub batch_size: usize,
    pub next_check: Duration,
}

impl GovernanceDecision {
    pub const fn defer(reason: &'static str, next: Duration) -> Self {
        Self {
            run: false,
            reason,
            batch_size: 0,
            next_check: next,
        }
    }
}

pub struct Governance;

impl Governance {
    pub const IDLE_DRAIN_MS: i64 = 60_000;

    pub fn decide(
        i: GovernanceInputs,
        g: &GovernanceSettings,
        c: &CaptureSettings,
        b: &PerfBudget,
    ) -> GovernanceDecision {
        if g.pause_on_battery && i.on_battery {
            return GovernanceDecision::defer("battery", Duration::from_secs(30));
        }
        if c.pause_on_fullscreen
            && matches!(
                i.notification,
                UserNotificationState::FullscreenD3D | UserNotificationState::Presentation
            )
        {
            return GovernanceDecision::defer("fullscreen", Duration::from_secs(15));
        }
        if !b.never_defer && i.cpu_percent > g.defer_cpu_percent as f64 {
            return GovernanceDecision::defer("cpu", Duration::from_secs(10));
        }
        if !b.never_defer
            && let Some(gpu) = i.gpu_percent
            && gpu > g.defer_gpu_percent as f64
        {
            return GovernanceDecision::defer("gpu", Duration::from_secs(10));
        }
        if !b.never_defer && i.gpu_pending && g.defer_gpu_percent < 100 {
            return GovernanceDecision::defer("gpu-wait", Duration::from_secs(1));
        }
        let idle = i.user_idle_ms >= Self::IDLE_DRAIN_MS;
        let (batch_size, next_ms) = if b.continuous {
            (b.batch_idle.0, 0)
        } else if idle {
            b.batch_idle
        } else {
            b.batch_active
        };
        GovernanceDecision {
            run: true,
            reason: if idle { "idle-drain" } else { "ok" },
            batch_size,
            next_check: Duration::from_millis(next_ms),
        }
    }

    pub fn defer_image_embedding(defer_images: bool, user_idle_ms: i64) -> bool {
        defer_images && user_idle_ms < Self::IDLE_DRAIN_MS
    }

    pub fn pause_keyframes(n: UserNotificationState, c: &CaptureSettings) -> bool {
        c.pause_on_fullscreen
            && matches!(
                n,
                UserNotificationState::FullscreenD3D | UserNotificationState::Presentation
            )
    }

    pub(crate) unsafe fn apply_eco_qos(process: HANDLE, idle_priority: bool) -> bool {
        // SAFETY: Caller guarantees process is a valid process handle with PROCESS_SET_INFORMATION access.
        let ok = unsafe { Self::set_process_eco_qos(process, true) };
        if idle_priority {
            // SAFETY: Caller guarantees process is a valid process handle alive for the call.
            unsafe {
                let _ = SetPriorityClass(process, IDLE_PRIORITY_CLASS);
            }
        }
        ok
    }

    pub(crate) unsafe fn set_process_eco_qos(process: HANDLE, on: bool) -> bool {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: if on {
                PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            } else {
                0
            },
        };
        // SAFETY: Caller guarantees process is a valid handle and state is a valid PROCESS_POWER_THROTTLING_STATE matching the passed byte size.
        unsafe {
            SetProcessInformation(
                process,
                ProcessPowerThrottling,
                (&raw const state).cast::<c_void>(),
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        }
        .is_ok()
    }

    pub fn set_thread_eco_qos(on: bool) -> bool {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: if on {
                PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            } else {
                0
            },
        };
        // SAFETY: GetCurrentThread returns the current-thread pseudo-handle and state is a valid struct matching the passed byte size.
        unsafe {
            SetThreadInformation(
                GetCurrentThread(),
                ThreadPowerThrottling,
                (&raw const state).cast::<c_void>(),
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        }
        .is_ok()
    }

    pub fn apply_eco_qos_to_current_thread() -> bool {
        Self::set_thread_eco_qos(true)
    }
}

pub struct SystemProbe {
    last_idle: u64,
    last_total: u64,
}

impl SystemProbe {
    pub fn new() -> Self {
        let mut p = Self {
            last_idle: 0,
            last_total: 0,
        };
        let _ = p.cpu_percent();
        p
    }

    pub fn cpu_percent(&mut self) -> f64 {
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: idle, kernel, and user are valid writable stack FILETIME values for the duration of the call.
        if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
            return 0.0;
        }
        let idle_v = filetime_to_u64(idle);
        let total = filetime_to_u64(kernel).wrapping_add(filetime_to_u64(user));
        let d_idle = idle_v.wrapping_sub(self.last_idle);
        let d_total = total.wrapping_sub(self.last_total);
        self.last_idle = idle_v;
        self.last_total = total;
        if d_total == 0 {
            return 0.0;
        }
        (100.0 * d_total.saturating_sub(d_idle) as f64 / d_total as f64).clamp(0.0, 100.0)
    }

    pub fn on_battery() -> bool {
        let mut s = SYSTEM_POWER_STATUS::default();
        // SAFETY: s is a valid writable stack SYSTEM_POWER_STATUS struct.
        if unsafe { GetSystemPowerStatus(&mut s) }.is_err() {
            return false;
        }
        s.ACLineStatus == 0
    }

    pub fn notification() -> UserNotificationState {
        // SAFETY: SHQueryUserNotificationState takes no borrowed pointers and returns the shell notification state enum.
        let n = match unsafe { SHQueryUserNotificationState() } {
            Ok(st) => UserNotificationState::from_raw(st.0),
            Err(_) => UserNotificationState::Unknown,
        };
        if matches!(
            n,
            UserNotificationState::FullscreenD3D | UserNotificationState::Presentation
        ) {
            return n;
        }
        if crate::scheduling::fullscreen::foreground_fullscreen_pid().is_some() {
            return UserNotificationState::FullscreenD3D;
        }
        n
    }

    pub fn inputs(&mut self, s: &Settings, own_gpu_pids: impl FnOnce() -> Vec<u32>) -> GovernanceInputs {
        let mut i = GovernanceInputs {
            cpu_percent: self.cpu_percent(),
            gpu_percent: None,
            gpu_pending: false,
            on_battery: Self::on_battery(),
            notification: Self::notification(),
            user_idle_ms: crate::native::idle_milliseconds(),
        };
        if !s.budget.never_defer && Governance::decide(i, &s.governance, &s.capture, &s.budget).run {
            i.set_gpu(gpu_counters(), own_gpu_pids);
        }
        i
    }
}

impl Default for SystemProbe {
    fn default() -> Self {
        Self::new()
    }
}

pub fn busiest_engine_percent(items: &[(String, f64)], exclude_pids: &[u32]) -> f64 {
    let mut per_engine: HashMap<String, f64> = HashMap::new();
    for (name, val) in items {
        let lower = name.to_ascii_lowercase();
        let Some(engtype) = pdh_instance_engtype(&lower) else {
            continue;
        };
        if !engtype.starts_with("3d") && !is_compute_engine(engtype) {
            continue;
        }
        if pdh_instance_pid(&lower).is_some_and(|p| exclude_pids.contains(&p)) {
            continue;
        }
        let Some(at) = lower.find("luid_") else {
            continue;
        };
        *per_engine.entry(lower[at..].to_string()).or_insert(0.0) += val;
    }
    per_engine.values().copied().fold(0.0_f64, f64::max).min(100.0)
}

#[cfg(test)]
mod tests {
    use br_contracts::{PerfMode, performance};

    use super::*;

    fn inputs(
        cpu_percent: f64,
        gpu_percent: Option<f64>,
        on_battery: bool,
        notification: UserNotificationState,
        user_idle_ms: i64,
    ) -> GovernanceInputs {
        GovernanceInputs {
            cpu_percent,
            gpu_percent,
            gpu_pending: false,
            on_battery,
            notification,
            user_idle_ms,
        }
    }

    #[test]
    fn an_unknown_gpu_load_waits_and_missing_counters_do_not_ag1() {
        let _why = br_testwhy::why!("s22 AG1: with gpuYield off and more than 60 s between captures the first GPU read has no value; it counted as a free GPU and a whole batch ran beside a game; the batch waits 1 s for the second read, a PC without GPU counters still runs at once");
        let (mut g, c) = (GovernanceSettings::default(), CaptureSettings::default());
        let (_, b) = performance::table(PerfMode::Normal);
        let read = |r: GpuRead| {
            let mut i = inputs(5.0, None, false, UserNotificationState::AcceptsNotifications, 0);
            i.set_gpu(r, Vec::new);
            i
        };
        let (missing, pending) = (read(GpuRead::Unavailable), read(GpuRead::Pending));
        let d = Governance::decide(pending, &g, &c, &b);
        assert!(!d.run);
        assert_eq!(("gpu-wait", Duration::from_secs(1)), (d.reason, d.next_check));
        assert!(Governance::decide(missing, &g, &c, &b).run);
        g.defer_gpu_percent = 100;
        assert!(Governance::decide(pending, &g, &c, &b).run, "a limit of 100 % never defers");
        g.defer_gpu_percent = 60;
        let (_, full) = performance::table(PerfMode::FullSteam);
        assert!(Governance::decide(pending, &g, &c, &full).run);
    }

    #[test]
    fn decide_uses_budget_batches() {
        let _why = br_testwhy::why!("documented: Governance::decide applies active performance-mode batch size and check interval from PerfBudget (0eacca9, agents.md 3.2)");
        let g = GovernanceSettings::default();
        let c = CaptureSettings::default();
        let (_, b_low) = performance::table(PerfMode::Throttled);
        let d_act = Governance::decide(
            inputs(5.0, Some(0.0), false, UserNotificationState::AcceptsNotifications, 0),
            &g,
            &c,
            &b_low,
        );
        assert!(d_act.run);
        assert_eq!(2, d_act.batch_size);
        assert_eq!(Duration::from_millis(6_000), d_act.next_check);

        let (_, b_high) = performance::table(PerfMode::High);
        let d_hi = Governance::decide(
            inputs(5.0, Some(0.0), false, UserNotificationState::AcceptsNotifications, 0),
            &g,
            &c,
            &b_high,
        );
        assert_eq!(8, d_hi.batch_size);
        assert_eq!(Duration::from_millis(2_000), d_hi.next_check);

        let (_, b_fsa) = performance::table(PerfMode::FullSteam);
        let d_fsa = Governance::decide(
            inputs(5.0, Some(0.0), false, UserNotificationState::AcceptsNotifications, 0),
            &g,
            &c,
            &b_fsa,
        );
        assert_eq!(Duration::ZERO, d_fsa.next_check);
    }

    #[test]
    fn never_defer_skips_cpu_and_gpu_checks() {
        let _why = br_testwhy::why!("documented: Full Steam performance mode sets never_defer so high CPU/GPU load does not defer indexing (0eacca9, agents.md 3.2)");
        let g = GovernanceSettings::default();
        let c = CaptureSettings::default();
        let (_, b_fsa) = performance::table(PerfMode::FullSteam);
        let d = Governance::decide(
            inputs(99.0, Some(99.0), false, UserNotificationState::AcceptsNotifications, 0),
            &g,
            &c,
            &b_fsa,
        );
        assert!(d.run);
        assert_eq!(Duration::ZERO, d.next_check);
    }

    #[test]
    fn gpu_load_counts_every_adapter_and_skips_own_processes() {
        let _why = br_testwhy::why!("documented: GPU load probe measures busiest 3D/compute engine across all adapters and excludes agent/worker PIDs (959103c, agents.md 3.2)");
        let items = vec![
            ("pid_10_luid_0x0_0x100_phys_0_eng_0_engtype_3D".to_string(), 30.0),
            ("pid_11_luid_0x0_0x100_phys_0_eng_0_engtype_3D".to_string(), 25.0),
            ("pid_20_luid_0x0_0x200_phys_0_eng_0_engtype_3D".to_string(), 85.0),
            ("pid_20_luid_0x0_0x200_phys_0_eng_3_engtype_VideoDecode".to_string(), 99.0),
            ("pid_30_luid_0x0_0x200_phys_0_eng_1_engtype_Compute_0".to_string(), 70.0),
        ];
        assert_eq!(85.0, busiest_engine_percent(&items, &[]));
        assert_eq!(70.0, busiest_engine_percent(&items, &[20]));
        assert_eq!(55.0, busiest_engine_percent(&items, &[20, 30]));
        assert_eq!(0.0, busiest_engine_percent(&[], &[]));
    }

    #[test]
    fn battery_and_fullscreen_still_pause_in_full_steam() {
        let _why = br_testwhy::why!("documented: battery and fullscreen still defer indexing even when Full Steam never_defer is active (0eacca9, agents.md 3.2)");
        let g = GovernanceSettings::default();
        let c = CaptureSettings::default();
        let (_, b_fsa) = performance::table(PerfMode::FullSteam);
        let d_bat = Governance::decide(
            inputs(5.0, Some(0.0), true, UserNotificationState::AcceptsNotifications, 0),
            &g,
            &c,
            &b_fsa,
        );
        assert!(!d_bat.run);
        assert_eq!("battery", d_bat.reason);

        let d_fs = Governance::decide(
            inputs(5.0, Some(0.0), false, UserNotificationState::FullscreenD3D, 0),
            &g,
            &c,
            &b_fsa,
        );
        assert!(!d_fs.run);
        assert_eq!("fullscreen", d_fs.reason);
    }
}
