// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.5 `governance.gpuYield` in the agent: every few seconds it asks [`GpuApps`] which other
//! programs run AI work on a GPU. While one does (and for a minute after), or while an IPC
//! client asked with `gpu yield`, BetterRecall yields: the worker restarts with its model
//! devices set to the NPU-else-CPU (`br_contracts::gpu_yield::worker_settings_while_yielding`),
//! which frees the video memory its models held, and in `pause` indexing waits too.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use br_contracts::{GpuProgram, GpuYieldMode, GpuYieldStatus, Settings, YieldHold};
use chrono::{DateTime, Utc};

use crate::native::tick_count64;
use crate::scheduling::GpuApps;

/// What a tick changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YieldChange {
    pub active: bool,
}

pub struct GpuYield {
    apps: Mutex<GpuApps>,
    hold: Mutex<YieldHold>,
    /// The programs of the last scan.
    programs: Mutex<Vec<GpuProgram>>,
    /// An IPC `gpu yield` request: until when, and the name the client gave.
    requested: Mutex<Option<(DateTime<Utc>, String)>>,
    active: AtomicBool,
    pausing: AtomicBool,
}

impl GpuYield {
    /// Longest `gpu yield` request, in seconds.
    pub const MAX_REQUEST_S: u64 = 86_400;

    pub fn new(install_dir: &Path) -> Self {
        Self {
            apps: Mutex::new(GpuApps::new(install_dir)),
            hold: Mutex::new(YieldHold::default()),
            programs: Mutex::new(Vec::new()),
            requested: Mutex::new(None),
            active: AtomicBool::new(false),
            pausing: AtomicBool::new(false),
        }
    }

    /// BetterRecall gives the GPU away now: the worker runs without it.
    pub fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Indexing waits (`pause` while yielding).
    pub fn pausing(&self) -> bool {
        self.pausing.load(Ordering::Acquire)
    }

    /// One scan; `Some` when the yield started or ended.
    pub fn tick(&self, s: &Settings, now: DateTime<Utc>) -> Option<YieldChange> {
        let mode = GpuYieldMode::parse(&s.governance.gpu_yield);
        let found = if mode == GpuYieldMode::Off {
            Vec::new()
        } else {
            self.apps.lock().unwrap_or_else(|e| e.into_inner()).scan()
        };
        let requested = {
            let mut r = self.requested.lock().unwrap_or_else(|e| e.into_inner());
            if r.as_ref().is_some_and(|(until, _)| *until <= now) {
                *r = None;
            }
            r.is_some()
        };
        // An IPC request counts as a sighting, so it goes through the same hold and cooldown
        // (a client that asks and releases in a loop cannot restart the worker in a loop).
        let seen = !found.is_empty() || requested;
        *self.programs.lock().unwrap_or_else(|e| e.into_inner()) = found;
        let active = {
            let mut h = self.hold.lock().unwrap_or_else(|e| e.into_inner());
            // `off` only stops the scan; a yield in force still ends through the hold and
            // cooldown, so switching the setting back and forth cannot loop either.
            h.sample(tick_count64(), seen);
            h.active
        };
        self.pausing
            .store(active && mode == GpuYieldMode::Pause, Ordering::Release);
        let was = self.active.swap(active, Ordering::AcqRel);
        (was != active).then_some(YieldChange { active })
    }

    /// `gpu yield <seconds> [name]` from an IPC client.
    pub fn request(&self, until: DateTime<Utc>, by: &str) {
        *self.requested.lock().unwrap_or_else(|e| e.into_inner()) = Some((until, by.to_string()));
    }

    /// `gpu release`: ends an IPC request. The yield itself ends after the hold and cooldown, and
    /// not while a program still uses the GPU.
    pub fn release(&self) {
        *self.requested.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// `status.gpuYield`: present while yielding.
    pub fn status(&self, s: &Settings) -> Option<GpuYieldStatus> {
        if !self.active() {
            return None;
        }
        let mut programs = self.programs.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let req = self.requested.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some((_, ref by)) = req {
            programs.push(GpuProgram {
                pid: 0,
                name: by.clone(),
                vram_mb: 0,
                runtime: "ipc".to_string(),
            });
        }
        Some(GpuYieldStatus {
            mode: GpuYieldMode::parse(&s.governance.gpu_yield).as_str().to_string(),
            programs,
            requested_until: req.map(|(until, _)| until),
        })
    }

    /// The log line for a change.
    pub fn describe(&self, c: YieldChange, s: &Settings) -> String {
        if !c.active {
            return "gpu yield: ended, models may use the GPU again".to_string();
        }
        let names: Vec<String> = self
            .status(s)
            .map(|st| {
                st.programs
                    .iter()
                    .map(|p| {
                        if p.vram_mb > 0 {
                            format!("{} ({}, {} MB)", p.name, p.runtime, p.vram_mb)
                        } else {
                            format!("{} ({})", p.name, p.runtime)
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        format!(
            "gpu yield ({}): {}; models move to the NPU or CPU",
            GpuYieldMode::parse(&s.governance.gpu_yield).as_str(),
            if names.is_empty() {
                "a program held the GPU in the last minute".to_string()
            } else {
                names.join(", ")
            }
        )
    }
}
