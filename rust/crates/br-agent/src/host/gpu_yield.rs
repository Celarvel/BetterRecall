// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5 `governance.gpuYield` in the agent: every few seconds it asks [`GpuApps`] which other
//! programs run AI work on a GPU.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use br_contracts::{GpuProgram, GpuYieldMode, GpuYieldStatus, Settings, YieldHold};
use chrono::{DateTime, Utc};

use crate::native::tick_count64;
use crate::scheduling::GpuApps;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YieldChange {
    pub active: bool,
}

pub struct GpuYield {
    // LOCK: Never nest apps, hold, programs, cards, or requested; apps.scan() runs without holding the other locks.
    apps: Mutex<GpuApps>,
    hold: Mutex<YieldHold>,
    programs: Mutex<Vec<GpuProgram>>,
    cards: Mutex<HashSet<u64>>,
    requested: Mutex<Option<(DateTime<Utc>, String)>>,
    active: AtomicBool,
    pausing: AtomicBool,
}

impl GpuYield {
    pub const MAX_REQUEST_S: u64 = 86_400;

    pub fn new(install_dir: &Path) -> Self {
        Self {
            apps: Mutex::new(GpuApps::new(install_dir)),
            hold: Mutex::new(YieldHold::default()),
            programs: Mutex::new(Vec::new()),
            cards: Mutex::default(),
            requested: Mutex::new(None),
            active: AtomicBool::new(false),
            pausing: AtomicBool::new(false),
        }
    }

    pub fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub fn pausing(&self) -> bool {
        self.pausing.load(Ordering::Acquire)
    }

    pub fn sees_programs(&self) -> bool {
        !self.programs.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub fn is_requested(&self) -> bool {
        self.requested.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    pub fn cards_in_use(&self) -> HashSet<u64> {
        self.cards.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn tick(
        &self,
        s: &Settings,
        now: DateTime<Utc>,
        fullscreen_pid: Option<u32>,
    ) -> Option<YieldChange> {
        let mode = GpuYieldMode::parse(&s.governance.gpu_yield);
        let (found, cards) = if mode == GpuYieldMode::Off {
            Default::default()
        } else {
            let mut apps = self.apps.lock().unwrap_or_else(|e| e.into_inner());
            (apps.scan(fullscreen_pid), apps.cards())
        };
        let requested = {
            let mut r = self.requested.lock().unwrap_or_else(|e| e.into_inner());
            if r.as_ref().is_some_and(|(until, _)| *until <= now) {
                *r = None;
            }
            r.is_some()
        };
        let seen = !found.is_empty() || requested;
        *self.programs.lock().unwrap_or_else(|e| e.into_inner()) = found;
        *self.cards.lock().unwrap_or_else(|e| e.into_inner()) = cards;
        let active = {
            let mut h = self.hold.lock().unwrap_or_else(|e| e.into_inner());
            h.sample(tick_count64(), seen);
            h.active
        };
        self.pausing
            .store(active && mode == GpuYieldMode::Pause, Ordering::Release);
        let was = self.active.swap(active, Ordering::AcqRel);
        (was != active).then_some(YieldChange { active })
    }

    pub fn request(&self, until: DateTime<Utc>, by: &str) {
        *self.requested.lock().unwrap_or_else(|e| e.into_inner()) = Some((until, by.to_string()));
    }

    pub fn release(&self) {
        *self.requested.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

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
                            format!("a program ({}, {} MB)", p.runtime, p.vram_mb)
                        } else {
                            format!("a program ({})", p.runtime)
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
